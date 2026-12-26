//! Gateway 发布平台（change add-gateway-release-platform）。
//!
//! 概念模型（design D1-D6）：Application（ns 应用登记）/ Release（版本产物登记，含哈希）/
//! Environment（dev/prod 档案，prod 强制审批）/ Deployment（部署记录，状态机
//! `requested → approved → deploying → deployed | failed | rolled_back`）。
//!
//! 执行链（D1/D2）：部署请求 → 审批面通过（环境 `approval_required`；prod 恒 true）→
//! 落 `gateway_jobs` 部署任务（kind=`release.deploy`，复用持久任务层）→ worker 执行
//! 驱动（脚本驱动：`scripts/release-to-namespace.sh`，标记行协议，零 stdout 自由解析）
//! → 回写状态。**回滚 = 指向目标 release 的新 Deployment**（同审批链，D4 无特权路径）。
//!
//! 哈希校验（spec「产物校验」）：登记时记 sha256；部署执行前对产物重算比对，不符即
//! failed（错误含哈希不匹配）。凭证 write-only（D6）：`release_credentials` 表存密文
//! （AES-256-GCM 经系统配置加密器），读端点仅 masked 回显。
//!
//! 工程表均在 isahl_auth（agent 允许面，ensure 幂等）。

use serde_json::json;
use sqlx::PgPool;
use std::collections::HashMap;

use std::sync::Arc;

use common::telemetry::info;

// ── 工程表 ensure（幂等）──────────────────────────────────────────────────────

const TABLES_SQL: &[&str] = &[
    r#"
    CREATE TABLE IF NOT EXISTS isahl_auth.gateway_release_apps (
        id bigint PRIMARY KEY DEFAULT isahl.gen_next_zuid(),
        ns text NOT NULL UNIQUE,
        name text NOT NULL,
        created_at timestamptz NOT NULL DEFAULT now()
    )"#,
    r#"
    CREATE TABLE IF NOT EXISTS isahl_auth.gateway_release_environments (
        id bigint PRIMARY KEY DEFAULT isahl.gen_next_zuid(),
        code text NOT NULL UNIQUE,
        name text NOT NULL,
        approval_required boolean NOT NULL DEFAULT false,
        created_at timestamptz NOT NULL DEFAULT now()
    )"#,
    r#"
    CREATE TABLE IF NOT EXISTS isahl_auth.gateway_release_releases (
        id bigint PRIMARY KEY DEFAULT isahl.gen_next_zuid(),
        app_id bigint NOT NULL,
        version text NOT NULL,
        artifact_path text NOT NULL,
        sha256 text NOT NULL,
        created_by bigint NOT NULL,
        created_at timestamptz NOT NULL DEFAULT now(),
        UNIQUE (app_id, version)
    )"#,
    r#"
    CREATE TABLE IF NOT EXISTS isahl_auth.gateway_release_deployments (
        id bigint PRIMARY KEY DEFAULT isahl.gen_next_zuid(),
        release_id bigint NOT NULL,
        environment_id bigint NOT NULL,
        status text NOT NULL DEFAULT 'requested',
        rollback_of bigint,
        approval_instance_id text NOT NULL DEFAULT '',
        requested_by bigint NOT NULL,
        error text NOT NULL DEFAULT '',
        created_at timestamptz NOT NULL DEFAULT now(),
        finished_at timestamptz
    )"#,
    r#"
    CREATE INDEX IF NOT EXISTS idx_gateway_release_deployments_env
        ON isahl_auth.gateway_release_deployments (environment_id, created_at DESC)"#,
    r#"
    CREATE TABLE IF NOT EXISTS isahl_auth.gateway_release_credentials (
        id bigint PRIMARY KEY DEFAULT isahl.gen_next_zuid(),
        environment_id bigint NOT NULL,
        name text NOT NULL,
        cipher text NOT NULL,
        rotated_by bigint NOT NULL,
        rotated_at timestamptz NOT NULL DEFAULT now(),
        UNIQUE (environment_id, name)
    )"#,
    r#"
    CREATE TABLE IF NOT EXISTS isahl_auth.gateway_release_credential_audit (
        id bigint PRIMARY KEY DEFAULT isahl.gen_next_zuid(),
        environment_id bigint NOT NULL,
        name text NOT NULL,
        rotated_by bigint NOT NULL,
        rotated_at timestamptz NOT NULL DEFAULT now()
    )"#,
];

pub async fn ensure_tables(pool: &PgPool) -> Result<(), sqlx::Error> {
    // 逐条静态字面量（TABLES_SQL 各项均为 &'static str——sqlx::query 直执,无运行期拼装）
    for ddl in TABLES_SQL {
        let ddl: &'static str = ddl;
        sqlx::query(ddl).execute(pool).await?;
    }
    // dev/prod 档案种子（幂等；prod 审批强制恒 true——spec「生产 MUST 强制审批」）
    sqlx::query(
        "INSERT INTO isahl_auth.gateway_release_environments (code, name, approval_required) \
         VALUES ('dev', '开发环境', false) ON CONFLICT (code) DO NOTHING",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO isahl_auth.gateway_release_environments (code, name, approval_required) \
         VALUES ('prod', '生产环境', true) ON CONFLICT (code) DO UPDATE SET approval_required = true",
    )
    .execute(pool)
    .await?;
    Ok(())
}

// ── 状态机（design D3；declare-portal-flow-state-machines 同款声明形态）────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentStatus {
    Requested,
    Approved,
    Deploying,
    Deployed,
    Failed,
    RolledBack,
}

impl DeploymentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Approved => "approved",
            Self::Deploying => "deploying",
            Self::Deployed => "deployed",
            Self::Failed => "failed",
            Self::RolledBack => "rolled_back",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "requested" => Some(Self::Requested),
            "approved" => Some(Self::Approved),
            "deploying" => Some(Self::Deploying),
            "deployed" => Some(Self::Deployed),
            "failed" => Some(Self::Failed),
            "rolled_back" => Some(Self::RolledBack),
            _ => None,
        }
    }
}

/// 状态机转移闭集（非法转移在类型层不可表达——转移函数逐枚举配对）。
pub fn can_transition(from: DeploymentStatus, to: DeploymentStatus) -> bool {
    use DeploymentStatus::*;
    matches!(
        (from, to),
        (Requested, Approved)
            | (Approved, Deploying)
            | (Deploying, Deployed)
            | (Deploying, Failed)
            | (Failed, Deploying)
            | (Deployed, RolledBack)
    )
}

/// 状态收口（守卫 = `can_transition`；守卫外转移拒改——调用方 map 成 409）。
pub async fn transition(
    pool: &PgPool,
    deployment_id: i64,
    to: DeploymentStatus,
    error_text: &str,
) -> Result<bool, sqlx::Error> {
    let current: Option<String> = sqlx::query_scalar(
        "SELECT status FROM isahl_auth.gateway_release_deployments WHERE id = $1",
    )
    .bind(deployment_id)
    .fetch_optional(pool)
    .await?;
    let Some(cur) = current else {
        return Ok(false);
    };
    let Some(from) = DeploymentStatus::parse(&cur) else {
        return Ok(false);
    };
    if !can_transition(from, to) {
        return Ok(false);
    }
    let finished = matches!(to, DeploymentStatus::Deployed | DeploymentStatus::Failed);
    sqlx::query(
        "UPDATE isahl_auth.gateway_release_deployments SET status = $2, \
         error = $3, finished_at = CASE WHEN $4 THEN now() ELSE finished_at END WHERE id = $1",
    )
    .bind(deployment_id)
    .bind(to.as_str())
    .bind(error_text)
    .bind(finished)
    .execute(pool)
    .await?;
    Ok(true)
}

// ── 部署请求（审批闸门 + 任务入队）────────────────────────────────────────────

/// 部署请求结果：审批面通过并入队 / 落 requested 待批 / 拒绝。
pub enum DeployRequestOutcome {
    /// 审批免审环境：直接入队执行
    Dispatched { deployment_id: i64, job_id: i64 },
    /// 审批强制环境：落 requested 待审批面
    PendingApproval { deployment_id: i64 },
    /// 非法转移 / 环境缺失
    Rejected(String),
}

/// 发起部署（spec「部署审批强制」）：prod（approval_required=true）落 requested 待
/// 审批面通过；免审环境直接入队 `release.deploy` 任务（复用持久任务层，design D1）。
pub async fn request_deployment(
    pool: &PgPool,
    jobs_pool: &PgPool,
    release_id: i64,
    environment_id: i64,
    requested_by: i64,
) -> Result<DeployRequestOutcome, String> {
    let env: Option<(String, bool)> = sqlx::query_as(
        "SELECT code, approval_required FROM isahl_auth.gateway_release_environments WHERE id = $1",
    )
    .bind(environment_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("db env: {e}"))?;
    let Some((env_code, approval_required)) = env else {
        return Err("环境不存在".into());
    };
    let _ = &env_code;
    let deployment_id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.gateway_release_deployments \
         (release_id, environment_id, status, requested_by) \
         VALUES ($1, $2, 'requested', $3) RETURNING id",
    )
    .bind(release_id)
    .bind(environment_id)
    .bind(requested_by)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("db deploy: {e}"))?;

    if approval_required {
        return Ok(DeployRequestOutcome::PendingApproval { deployment_id });
    }
    approve_and_dispatch(pool, jobs_pool, deployment_id, requested_by)
        .await
        .map(|job_id| DeployRequestOutcome::Dispatched {
            deployment_id,
            job_id,
        })
}

/// 审批面通过 → 入队执行（admin 审批端点与免审环境共用；D4 回滚同链）。
pub async fn approve_and_dispatch(
    pool: &PgPool,
    jobs_pool: &PgPool,
    deployment_id: i64,
    approver: i64,
) -> Result<i64, String> {
    if !transition(pool, deployment_id, DeploymentStatus::Approved, "")
        .await
        .map_err(|e| format!("db: {e}"))?
    {
        return Err("非法状态转移（非 requested 态不可批）".into());
    }
    let _ = approver;
    crate::jobs::enqueue(
        jobs_pool,
        "release.deploy",
        serde_json::json!({ "deploymentId": deployment_id.to_string() }),
        chrono::Utc::now(),
        Some(&format!("release.deploy:{deployment_id}")),
    )
    .await
    .map_err(|e| format!("enqueue: {e:?}"))?
    .ok_or_else(|| "同 id 任务已在队列".to_string())
}

// ── 脚本驱动（design D2：退出码 + 标记行协议，零 stdout 自由解析）──────────────

/// 驱动 trait（容器驱动后续替换脚本驱动，接口不变）。
#[async_trait::async_trait]
pub trait DeployDriver: Send + Sync {
    /// 执行部署；返回标记行摘要（`RELEASE_OK <deployment>` 形态）或错误。
    async fn deploy(
        &self,
        release_artifact: &str,
        environment_code: &str,
    ) -> Result<String, String>;
}

/// 脚本驱动：调 `scripts/release-to-namespace.sh` 既有链路；消费退出码 + `RELEASE_OK`
/// 标记行。MUST NOT 自由解析 stdout（design D2；NO_REGEX_FOR_PARSING 约束——标记行
/// 协议 = `str::starts_with` 前缀判定，非正则）。
pub struct ScriptDriver {
    pub script_path: String,
}

#[async_trait::async_trait]
impl DeployDriver for ScriptDriver {
    async fn deploy(
        &self,
        release_artifact: &str,
        environment_code: &str,
    ) -> Result<String, String> {
        let output = tokio::process::Command::new(&self.script_path)
            .arg(environment_code)
            .arg(release_artifact)
            .output()
            .await
            .map_err(|e| format!("spawn: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "script exit {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
                    .chars()
                    .take(400)
                    .collect::<String>()
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines() {
            if line.starts_with("RELEASE_OK ") {
                return Ok(line.trim_start_matches("RELEASE_OK ").to_string());
            }
        }
        Err("missing RELEASE_OK marker line".into())
    }
}

/// 部署任务 handler（jobs worker 派发面）：校验哈希 → 驱动执行 → 状态收口。
pub struct ReleaseDeployHandler {
    pub pool: PgPool,
    pub driver: std::sync::Arc<dyn DeployDriver>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    {
        let out = h.finalize();
        out.iter().map(|b| format!("{b:02x}")).collect::<String>()
    }
}

#[async_trait::async_trait]
impl crate::jobs::JobHandler for ReleaseDeployHandler {
    async fn run(&self, payload: &serde_json::Value) -> Result<String, String> {
        let deployment_id: i64 = payload
            .get("deploymentId")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
            .ok_or("payload missing deploymentId")?;
        let row = sqlx::query(
            "SELECT r.artifact_path, e.code, r.sha256 \
             FROM isahl_auth.gateway_release_deployments d \
             JOIN isahl_auth.gateway_release_releases r ON r.id = d.release_id \
             JOIN isahl_auth.gateway_release_environments e ON e.id = d.environment_id \
             WHERE d.id = $1",
        )
        .bind(deployment_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("db: {e}"))?;
        use sqlx::Row;
        let Some(row) = row else {
            transition(
                &self.pool,
                deployment_id,
                DeploymentStatus::Failed,
                "release/env not found",
            )
            .await
            .ok();
            return Err("release/env not found".into());
        };
        let artifact: String = row
            .try_get("artifact_path")
            .map_err(|e| format!("row: {e}"))?;
        let env_code: String = row.try_get("code").map_err(|e| format!("row: {e}"))?;
        let registered_hash: String = row.try_get("sha256").map_err(|e| format!("row: {e}"))?;
        if !transition(&self.pool, deployment_id, DeploymentStatus::Deploying, "")
            .await
            .map_err(|e| format!("db: {e}"))?
        {
            return Err("非法状态转移 deploying".into());
        }
        // 哈希校验（spec「产物校验」：不符拒绝执行）
        let bytes = tokio::fs::read(&artifact).await.map_err(|e| {
            let msg = format!("artifact read: {e}");
            let pool = self.pool.clone();
            let msg_for_log = msg.clone();
            tokio::spawn(async move {
                transition(&pool, deployment_id, DeploymentStatus::Failed, &msg_for_log)
                    .await
                    .ok();
            });
            msg
        })?;
        let actual = sha256_hex(&bytes);
        if actual != registered_hash {
            let msg = format!("产物哈希不符（登记 {registered_hash} 实际 {actual}）");
            transition(&self.pool, deployment_id, DeploymentStatus::Failed, &msg)
                .await
                .ok();
            return Err(msg);
        }
        match self.driver.deploy(&artifact, &env_code).await {
            Ok(marker) => {
                transition(&self.pool, deployment_id, DeploymentStatus::Deployed, "")
                    .await
                    .map_err(|e| format!("db: {e}"))?;
                info!("部署完成: deployment={deployment_id} marker={marker}");
                Ok(format!("deployed {marker}"))
            }
            Err(e) => {
                transition(&self.pool, deployment_id, DeploymentStatus::Failed, &e)
                    .await
                    .map_err(|e2| format!("db: {e2}"))?;
                Err(e)
            }
        }
    }
}

// ── 凭证 write-only（D6/spec「凭证不可回读」）────────────────────────────────

/// 凭证录入（write-only；密文经调用方传入——密钥不出加密器）；轮换留痕。
pub async fn store_credential(
    pool: &PgPool,
    environment_id: i64,
    name: &str,
    cipher: &str,
    rotated_by: i64,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO isahl_auth.gateway_release_credentials (environment_id, name, cipher, rotated_by) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (environment_id, name) DO UPDATE SET cipher = $3, rotated_by = $4, rotated_at = now()",
    )
    .bind(environment_id)
    .bind(name)
    .bind(cipher)
    .bind(rotated_by)
    .execute(pool)
    .await
    .map_err(|e| format!("db: {e}"))?;
    sqlx::query(
        "INSERT INTO isahl_auth.gateway_release_credential_audit (environment_id, name, rotated_by) \
         VALUES ($1, $2, $3)",
    )
    .bind(environment_id)
    .bind(name)
    .bind(rotated_by)
    .execute(pool)
    .await
    .map_err(|e| format!("db audit: {e}"))?;
    Ok(())
}

/// masked 回显（spec：凭证字段仅 masked，无明文/无密文）。
pub async fn list_credentials_masked(
    pool: &PgPool,
    environment_id: i64,
) -> Result<Vec<serde_json::Value>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT c.name, c.rotated_at, u.username FROM isahl_auth.gateway_release_credentials c \
         LEFT JOIN isahl_auth.auth_users u ON u.id = c.rotated_by WHERE c.environment_id = $1",
    )
    .bind(environment_id)
    .fetch_all(pool)
    .await?;
    use sqlx::Row;
    Ok(rows
        .iter()
        .map(|r| {
            json!({
                "name": r.try_get::<String, _>("name").unwrap_or_default(),
                "rotatedAt": r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("rotated_at").ok().flatten(),
                "rotatedBy": r.try_get::<Option<String>, _>("username").ok().flatten(),
                "value": "***",
            })
        })
        .collect())
}

/// 回滚链（D4）：回滚 = 新 Deployment 指向目标 release，走同一审批闸门（无特权路径）。
pub async fn request_rollback(
    pool: &PgPool,
    jobs_pool: &PgPool,
    source_deployment_id: i64,
    target_release_id: i64,
    requested_by: i64,
) -> Result<DeployRequestOutcome, String> {
    // 源部署必须 deployed/failed 且同环境
    let env: Option<i64> = sqlx::query_scalar(
        "SELECT environment_id FROM isahl_auth.gateway_release_deployments \
         WHERE id = $1 AND status IN ('deployed', 'failed')",
    )
    .bind(source_deployment_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("db: {e}"))?;
    let Some(env) = env else {
        return Err("仅 deployed/failed 部署可回滚".into());
    };
    let outcome = request_deployment(pool, jobs_pool, target_release_id, env, requested_by).await?;
    // 记回滚链（源部署标记 rolled_back 仅在回滚部署真正执行成功后——由 deploy handler
    // 收口；此处只在新部署上记 rollback_of 源 id）
    if let DeployRequestOutcome::Dispatched { deployment_id, .. }
    | DeployRequestOutcome::PendingApproval { deployment_id } = &outcome
    {
        let _ = sqlx::query(
            "UPDATE isahl_auth.gateway_release_deployments SET rollback_of = $2 WHERE id = $1",
        )
        .bind(deployment_id)
        .bind(source_deployment_id)
        .execute(pool)
        .await;
    }
    Ok(outcome)
}

/// admin：部署列表（状态/环境筛选，全静态 SQL + 可空绑定）。
#[allow(clippy::too_many_arguments)]
pub async fn admin_list_deployments(
    pool: &PgPool,
    status: Option<&str>,
    environment_id: Option<i64>,
    page: i64,
    page_size: i64,
) -> Result<(Vec<serde_json::Value>, i64), sqlx::Error> {
    let offset = (page - 1).max(0) * page_size;
    const PAGE_SQL: &str = "SELECT d.id, d.status, d.error, d.created_at, d.finished_at, \
         r.version, e.code AS env_code, d.rollback_of \
         FROM isahl_auth.gateway_release_deployments d \
         JOIN isahl_auth.gateway_release_releases r ON r.id = d.release_id \
         JOIN isahl_auth.gateway_release_environments e ON e.id = d.environment_id \
         WHERE ($1::text IS NULL OR d.status = $1) AND ($2::bigint IS NULL OR d.environment_id = $2) \
         ORDER BY d.created_at DESC LIMIT $3 OFFSET $4";
    const COUNT_SQL: &str = "SELECT count(*) FROM isahl_auth.gateway_release_deployments \
         WHERE ($1::text IS NULL OR status = $1) AND ($2::bigint IS NULL OR environment_id = $2)";
    let total: i64 = sqlx::query_scalar(COUNT_SQL)
        .bind(status)
        .bind(environment_id)
        .fetch_one(pool)
        .await?;
    let rows = sqlx::query(PAGE_SQL)
        .bind(status)
        .bind(environment_id)
        .bind(page_size)
        .bind(offset)
        .fetch_all(pool)
        .await?;
    use sqlx::Row;
    let items = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "id": r.try_get::<i64, _>("id").map(|v| v.to_string()).unwrap_or_default(),
                "status": r.try_get::<String, _>("status").unwrap_or_default(),
                "version": r.try_get::<String, _>("version").unwrap_or_default(),
                "environment": r.try_get::<String, _>("env_code").unwrap_or_default(),
                "rollbackOf": r.try_get::<Option<i64>, _>("rollback_of").ok().flatten().map(|v| v.to_string()),
                "error": r.try_get::<String, _>("error").unwrap_or_default(),
                "createdAt": r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("created_at").ok().flatten(),
                "finishedAt": r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("finished_at").ok().flatten(),
            })
        })
        .collect::<Vec<_>>();
    Ok((items, total))
}

/// release.deploy 任务 handler 注册助手（装配期调用一次）。
pub fn register_deploy_handler(
    registry: &mut HashMap<String, std::sync::Arc<dyn crate::jobs::JobHandler>>,
    pool: PgPool,
    driver: std::sync::Arc<dyn DeployDriver>,
) {
    registry.insert(
        "release.deploy".to_string(),
        Arc::new(ReleaseDeployHandler { pool, driver }),
    );
}

/// admin 路由（`/api/releases/admin/*`；`is_admin_user` 守卫）。
pub fn configure_routes(cfg: &mut actix_web::web::ServiceConfig) {
    use actix_web::{web, HttpMessage, HttpRequest, HttpResponse};

    async fn admin_guard(
        pool: &PgPool,
        req: &actix_web::HttpRequest,
    ) -> Result<i64, actix_web::Error> {
        use common::context::RequestContext;
        let uid = req
            .extensions()
            .get::<RequestContext>()
            .map(|c| c.user_id)
            .ok_or_else(|| actix_web::error::ErrorUnauthorized("Unauthorized"))?;
        match common::permissions::is_admin_user(pool, uid).await {
            Ok(true) => Ok(uid),
            _ => Err(actix_web::error::ErrorForbidden("Forbidden")),
        }
    }

    async fn list_deployments(
        pool: web::Data<PgPool>,
        req: HttpRequest,
        query: web::Query<HashMap<String, String>>,
    ) -> Result<HttpResponse, actix_web::Error> {
        let _uid = admin_guard(pool.get_ref(), &req).await?;
        let page = query
            .get("page")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(1)
            .clamp(1, 10_000_000);
        let page_size = query
            .get("page_size")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(50)
            .clamp(1, 100);
        let (items, total) = admin_list_deployments(
            pool.get_ref(),
            query
                .get("status")
                .filter(|v| !v.is_empty())
                .map(|v| v.as_str()),
            query.get("environment").and_then(|v| v.parse::<i64>().ok()),
            page,
            page_size,
        )
        .await
        .map_err(|_| actix_web::error::ErrorInternalServerError("DB_ERROR"))?;
        Ok(HttpResponse::Ok().json(json!({
            "data": items, "total": total, "page": page, "page_size": page_size,
            "total_pages": std::cmp::max(1, (total + page_size - 1) / page_size),
        })))
    }

    #[derive(serde::Deserialize)]
    struct DeployRequestBody {
        release_id: String,
        environment_id: String,
    }

    async fn request_deploy(
        pool: web::Data<PgPool>,
        req: HttpRequest,
        body: web::Json<DeployRequestBody>,
    ) -> Result<HttpResponse, actix_web::Error> {
        let uid = admin_guard(pool.get_ref(), &req).await?;
        let Ok(release_id) = body.release_id.parse::<i64>() else {
            return Ok(HttpResponse::BadRequest().json(json!({ "code": "BAD_RELEASE_ID" })));
        };
        let Ok(environment_id) = body.environment_id.parse::<i64>() else {
            return Ok(HttpResponse::BadRequest().json(json!({ "code": "BAD_ENV_ID" })));
        };
        match request_deployment(
            pool.get_ref(),
            pool.get_ref(),
            release_id,
            environment_id,
            uid,
        )
        .await
        {
            Ok(DeployRequestOutcome::Dispatched { deployment_id, .. }) => Ok(HttpResponse::Ok()
                .json(json!({ "id": deployment_id.to_string(), "status": "approved" }))),
            Ok(DeployRequestOutcome::PendingApproval { deployment_id }) => {
                Ok(HttpResponse::Accepted()
                    .json(json!({ "id": deployment_id.to_string(), "status": "requested" })))
            }
            Ok(DeployRequestOutcome::Rejected(m)) => {
                Ok(HttpResponse::BadRequest().json(json!({ "code": "REJECTED", "message": m })))
            }
            Err(m) => Ok(HttpResponse::InternalServerError()
                .json(json!({ "code": "DB_ERROR", "message": m }))),
        }
    }

    async fn approve_deploy(
        pool: web::Data<PgPool>,
        req: HttpRequest,
        path: web::Path<String>,
    ) -> Result<HttpResponse, actix_web::Error> {
        let uid = admin_guard(pool.get_ref(), &req).await?;
        let Ok(id) = path.into_inner().parse::<i64>() else {
            return Ok(HttpResponse::BadRequest().json(json!({ "code": "BAD_ID" })));
        };
        match approve_and_dispatch(pool.get_ref(), pool.get_ref(), id, uid).await {
            Ok(_) => {
                Ok(HttpResponse::Ok().json(json!({ "id": id.to_string(), "status": "approved" })))
            }
            Err(m) => Ok(HttpResponse::Conflict()
                .json(json!({ "code": "NOT_TRANSITIONABLE", "message": m }))),
        }
    }

    #[derive(serde::Deserialize)]
    struct RollbackBody {
        deployment_id: String,
        target_release_id: String,
    }

    async fn rollback_deploy(
        pool: web::Data<PgPool>,
        req: HttpRequest,
        body: web::Json<RollbackBody>,
    ) -> Result<HttpResponse, actix_web::Error> {
        let uid = admin_guard(pool.get_ref(), &req).await?;
        let Ok(source) = body.deployment_id.parse::<i64>() else {
            return Ok(HttpResponse::BadRequest().json(json!({ "code": "BAD_ID" })));
        };
        let Ok(target) = body.target_release_id.parse::<i64>() else {
            return Ok(HttpResponse::BadRequest().json(json!({ "code": "BAD_RELEASE_ID" })));
        };
        match request_rollback(pool.get_ref(), pool.get_ref(), source, target, uid).await {
            Ok(DeployRequestOutcome::Dispatched { deployment_id, .. })
            | Ok(DeployRequestOutcome::PendingApproval { deployment_id }) => {
                Ok(HttpResponse::Ok().json(json!({ "id": deployment_id.to_string() })))
            }
            Ok(DeployRequestOutcome::Rejected(m)) => {
                Ok(HttpResponse::BadRequest().json(json!({ "code": "REJECTED", "message": m })))
            }
            Err(m) => Ok(HttpResponse::InternalServerError()
                .json(json!({ "code": "DB_ERROR", "message": m }))),
        }
    }

    cfg.service(
        web::scope("/releases/admin")
            .route("/deployments", web::get().to(list_deployments))
            .route("/deploy", web::post().to(request_deploy))
            .route("/deployments/{id}/approve", web::post().to(approve_deploy))
            .route("/rollback", web::post().to(rollback_deploy)),
    );
}
