//! ns 侧组织知识维护通道（change `add-org-public-knowledge-lifecycle`）
//!
//! 裁决落点：?02 = A（Gateway 数据面端点 + ns Module 管理页）；?01 = C（组织知识
//! **永久承载于既有 org 标注域**，不建独立表族）。
//!
//! 三操作：
//! - `POST /api/knowledge/entries`         新增（code 幂等：已存在 ⇒ skipped）
//! - `POST /api/knowledge/entries/revise`  修订（追加 `fk_previous` 新行，MUST NOT 改写既有行）
//! - `DELETE /api/knowledge/entries/{id}?table=…` 软删（`deleted_at` 置位）
//!
//! 硬约束：
//! - 目标表 MUST ∈ 知识域登记册且带 org 归属标注（`common::knowledge_domains::is_org_table`）；
//!   白名单解析、表名非自由输入（越界 400）。公共域维护归模型中心 / Meta 入库管线；
//! - 写径一律登记册编译期静态 SQL（本文件零知识表字面量）；
//! - 行级授权 fail-closed（`common::ngac_org::resolve_visible_ids` 单源语义）：判定失败 /
//!   不可见 ⇒ 403 恒定文案 + 审计 deny，MUST NOT 静默放行（与 ai-agent 检索铁律同口径）；
//! - 写审计（permit 与 deny）恒落 `isahl_audit.audit_events`；审计失败 fail-visible（500）；
//! - `parent_id` / 路径 `id` DTO 一律 string 承载（ID_JSON_PRECISION），入口 parse 为 i64。

use actix_web::{web, HttpMessage, HttpRequest, HttpResponse};
use common::audit::{record_audit_event_with_obligations, Decision, DecisionAudit};
use common::context::RequestContext;
use common::knowledge_domains::{self, KnowledgeTable};
use common::ngac_org::{resolve_visible_ids, VisibleScope};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

/// 越权 / 判定失败恒定文案（不泄露表名 / 可见集大小）
const DENIED_TEXT: &str = "数据无权访问";

/// org 域默认层级（`_t_`，与 standard 检索 `level` 过滤同词汇表）：组织级
const DEFAULT_LEVEL: &str = "enterprise";

// ─────────────────────────────── DTO ───────────────────────────────

#[derive(Debug, Deserialize)]
pub struct EntryPayload {
    /// 目标表（登记册 org 标注白名单解析）
    pub table: String,
    pub code: String,
    pub notice: String,
    #[serde(default)]
    pub comments: Option<String>,
    /// 体系挂接（string 承载 zuid；stan_body 形态无 fk_parent，忽略）
    #[serde(default)]
    pub parent_id: Option<String>,
    /// 层级（`_t_`；缺省 enterprise = 组织级）
    #[serde(default)]
    pub level: Option<String>,
    /// 法域（law 形态；`zc_id_subj-sovereign` 的 code 或 id 文本，缺省不写 fk_jurisdiction）
    #[serde(default)]
    pub jurisdiction: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MaintainResp {
    pub inserted: u32,
    pub skipped: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(with = "common::serde_zuid::opt")]
    pub id: Option<i64>,
    /// 修订前的现行条目 id（仅修订操作返回）
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(with = "common::serde_zuid::opt")]
    pub previous_id: Option<i64>,
}

// ─────────────────────────── 通用件（身份 / 白名单 / 审计） ───────────────────────────

/// 身份提取（PEP 中间件注入的 RequestContext）。
///
/// Err = boxed 响应：`HttpResponse` 直接作 `Err` 会撑大每个 `Result`（`clippy::result_large_err`）；
/// Box 后 8B，调用方解引用即原响应（语义不变——同 `doc_recognition.rs::verify_service_key` 形）。
fn identity(req: &HttpRequest) -> Result<(i64, String), Box<HttpResponse>> {
    match req.extensions().get::<RequestContext>() {
        Some(ctx) => Ok((ctx.user_id, ctx.email.clone())),
        None => Err(Box::new(
            HttpResponse::Unauthorized().json(serde_json::json!({"error": "未认证用户"})),
        )),
    }
}

/// 白名单解析：登记册 ∩ org 归属标注（越界 / 未标注 ⇒ 400 fail-visible）
// `HttpResponse` 直接作 `Err` 撑大 Result（clippy::result_large_err）——本函数与 audit/scope/parse_parent
// 一样被路由层 `?` 直接消费，Box 化需全调用面改形；同 doc_recognition.rs 先例就地豁免。
#[allow(clippy::result_large_err)]
fn org_table(table: &str) -> Result<&'static KnowledgeTable, HttpResponse> {
    match knowledge_domains::by_code(table) {
        Some(t) if knowledge_domains::is_org_table(t.table) => Ok(t),
        _ => Err(HttpResponse::BadRequest().json(serde_json::json!({
            "error": format!("目标表不在组织知识维护白名单: {table}")
        }))),
    }
}

/// 审计主体：username/email 优先，空值回落 `user:{user_id}`（与 `common::audit::record_audit_event`
/// 既有契约一致；`record_audit_event_with_obligations` 拒绝空 subject —— 默认 admin 的 email 为空，
/// 缺失回退会让「写入成功但审计失败」变成 500 且审计丢失）。
fn audit_subject(user_id: i64, email: &str) -> String {
    let trimmed = email.trim();
    if trimmed.is_empty() {
        format!("user:{user_id}")
    } else {
        trimmed.to_string()
    }
}

/// 审计（同步插入；失败 fail-visible——不静默丢审计行）
// Err=HttpResponse 被路由层 `?` 直接消费（result_large_err 就地豁免，理由同 org_table）
#[allow(clippy::result_large_err)]
async fn audit(
    pool: &PgPool,
    user_id: i64,
    email: &str,
    object_path: &str,
    operation: &str,
    decision: Decision,
    metadata: serde_json::Value,
) -> Result<(), HttpResponse> {
    record_audit_event_with_obligations(
        pool,
        DecisionAudit {
            user_id,
            subject: audit_subject(user_id, email),
            object_path: object_path.to_string(),
            operation: operation.to_string(),
            decision,
            metadata,
            obligations: Vec::new(),
        },
    )
    .await
    .map_err(|e| {
        HttpResponse::InternalServerError()
            .json(serde_json::json!({"error": format!("审计写入失败: {e}")}))
    })
}

/// 行级可见判定（纯函数，便于单测）：`row = None` = 新增（要求非空可见集）
fn row_visible(scope: &VisibleScope, row: Option<i64>) -> bool {
    if !scope.permitted {
        return false;
    }
    match (&scope.visible_ids, row) {
        (None, _) => true,
        (Some(ids), None) => !ids.is_empty(),
        (Some(ids), Some(id)) => ids.contains(&id),
    }
}

/// 行级授权门（fail-closed）：resolve 失败 / 不可见 ⇒ 403 + 审计 deny
// Err=HttpResponse 被路由层 `?` 直接消费（result_large_err 就地豁免，理由同 org_table）
#[allow(clippy::result_large_err)]
async fn visibility_gate(
    pool: &PgPool,
    user_id: i64,
    email: &str,
    table: &KnowledgeTable,
    action: &str,
    row: Option<i64>,
    object_path: &str,
) -> Result<(), HttpResponse> {
    let scope = match resolve_visible_ids(pool, user_id, table.table, action).await {
        Ok(scope) => scope,
        Err(e) => {
            common::telemetry::warn!(
                "knowledge maintain visibility degraded (fail-closed): {}",
                e
            );
            let _ = audit(
                pool,
                user_id,
                email,
                object_path,
                "knowledge.maintain",
                Decision::Deny,
                serde_json::json!({"reason": "visibility-unresolvable"}),
            )
            .await;
            return Err(HttpResponse::Forbidden().json(serde_json::json!({
                "error": DENIED_TEXT
            })));
        }
    };
    if !row_visible(&scope, row) {
        let _ = audit(
            pool,
            user_id,
            email,
            object_path,
            "knowledge.maintain",
            Decision::Deny,
            serde_json::json!({"reason": scope.reason}),
        )
        .await;
        return Err(HttpResponse::Forbidden().json(serde_json::json!({
            "error": DENIED_TEXT
        })));
    }
    Ok(())
}

// ─────────────────────────── 写径（登记册静态 SQL 形态分派） ───────────────────────────

// Err=HttpResponse 被路由层 `?` 直接消费（result_large_err 就地豁免，理由同 org_table）
#[allow(clippy::result_large_err)]
fn parse_parent(payload: &EntryPayload) -> Result<Option<i64>, HttpResponse> {
    payload
        .parent_id
        .as_deref()
        .map(str::parse::<i64>)
        .transpose()
        .map_err(|_| {
            HttpResponse::BadRequest().json(serde_json::json!({"error": "invalid parent_id"}))
        })
}

/// 新增写径（事务：insert + 现行 id 回读）。返回 (inserted?, id)——code 已存在 ⇒ (false, 现行 id)
async fn do_create(
    pool: &PgPool,
    t: &'static KnowledgeTable,
    payload: &EntryPayload,
) -> Result<(bool, Option<i64>), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let current: Option<i64> = sqlx::query_scalar(t.sql_current_by_code)
        .bind(&payload.code)
        .fetch_optional(&mut *tx)
        .await?;
    if current.is_some() {
        tx.commit().await?;
        return Ok((false, current));
    }
    let parent = payload
        .parent_id
        .as_deref()
        .map(str::parse::<i64>)
        .transpose()
        .ok()
        .flatten();
    let level = payload
        .level
        .clone()
        .unwrap_or_else(|| DEFAULT_LEVEL.to_string());
    if t.has_parent && t.has_jurisdiction {
        // law 形态：jurisdiction（code/id 文本）解析为 zc_id_subj-sovereign.id 写入；
        // 未提供 ⇒ None（fk_jurisdiction 维持 NULL），未登记 ⇒ 报错不写垃圾值。
        let jurisdiction_id =
            knowledge_domains::resolve_sovereign_id(pool, payload.jurisdiction.as_deref())
                .await
                .map_err(sqlx::Error::Protocol)?;
        sqlx::query(t.sql_insert)
            .bind(&payload.notice)
            .bind(&payload.code)
            .bind(&payload.comments)
            .bind(parent)
            .bind(jurisdiction_id)
            .execute(&mut *tx)
            .await?;
    } else if t.has_parent {
        sqlx::query(t.sql_insert)
            .bind(&payload.notice)
            .bind(&payload.code)
            .bind(&payload.comments)
            .bind(parent)
            .bind(level)
            .execute(&mut *tx)
            .await?;
    } else {
        sqlx::query(t.sql_insert)
            .bind(&payload.notice)
            .bind(&payload.code)
            .bind(&payload.comments)
            .bind(level)
            .execute(&mut *tx)
            .await?;
    }
    let id: i64 = sqlx::query_scalar(t.sql_current_by_code)
        .bind(&payload.code)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((true, Some(id)))
}

/// 修订写径（追加 fk_previous 新行；现行不存在 ⇒ Ok(None) = 404 面）
async fn do_revise(
    pool: &PgPool,
    t: &'static KnowledgeTable,
    payload: &EntryPayload,
) -> Result<Option<(i64, i64)>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let current: Option<i64> = sqlx::query_scalar(t.sql_current_by_code)
        .bind(&payload.code)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(previous) = current else {
        tx.commit().await?;
        return Ok(None);
    };
    let parent = payload
        .parent_id
        .as_deref()
        .map(str::parse::<i64>)
        .transpose()
        .ok()
        .flatten();
    let level = payload
        .level
        .clone()
        .unwrap_or_else(|| DEFAULT_LEVEL.to_string());
    let new_id: i64 = if t.has_parent && t.has_jurisdiction {
        // law 形态：fk_jurisdiction = zc_id_subj-sovereign.id（code/id 解析单源）；
        // 未提供 ⇒ None 维持 NULL，未登记 ⇒ 报错（不写通用 level 文本进 bigint 列）。
        let jurisdiction_id =
            knowledge_domains::resolve_sovereign_id(pool, payload.jurisdiction.as_deref())
                .await
                .map_err(sqlx::Error::Protocol)?;
        sqlx::query_scalar(t.sql_revise)
            .bind(&payload.notice)
            .bind(&payload.code)
            .bind(&payload.comments)
            .bind(parent)
            .bind(jurisdiction_id)
            .bind(previous)
            .fetch_one(&mut *tx)
            .await?
    } else if t.has_parent {
        sqlx::query_scalar(t.sql_revise)
            .bind(&payload.notice)
            .bind(&payload.code)
            .bind(&payload.comments)
            .bind(parent)
            .bind(level)
            .bind(previous)
            .fetch_one(&mut *tx)
            .await?
    } else {
        sqlx::query_scalar(t.sql_revise)
            .bind(&payload.notice)
            .bind(&payload.code)
            .bind(&payload.comments)
            .bind(level)
            .bind(previous)
            .fetch_one(&mut *tx)
            .await?
    };
    tx.commit().await?;
    Ok(Some((new_id, previous)))
}

/// 软删写径（返回是否命中）
async fn do_soft_delete(
    pool: &PgPool,
    t: &'static KnowledgeTable,
    id: i64,
) -> Result<bool, sqlx::Error> {
    let res = sqlx::query(t.sql_soft_delete)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

// ─────────────────────────────── handlers ───────────────────────────────

/// POST /api/knowledge/entries — 新增（code 幂等）
pub async fn create_entry(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<EntryPayload>,
) -> HttpResponse {
    let (user_id, email) = match identity(&req) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let t = match org_table(&body.table) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    if let Err(resp) = parse_parent(&body) {
        return resp;
    }
    let object_path = format!("knowledge:{}:{}", t.table, body.code);
    if let Err(resp) = visibility_gate(
        pool.get_ref(),
        user_id,
        &email,
        t,
        "write",
        None,
        &object_path,
    )
    .await
    {
        return resp;
    }

    let (inserted, id) = match do_create(pool.get_ref(), t, &body).await {
        Ok(v) => v,
        Err(e) => {
            return HttpResponse::InternalServerError()
                .json(serde_json::json!({"error": format!("knowledge create: {e}")}))
        }
    };
    if let Err(resp) = audit(
        pool.get_ref(),
        user_id,
        &email,
        &object_path,
        "knowledge.create",
        Decision::Permit,
        serde_json::json!({"table": t.table, "code": body.code, "inserted": inserted, "id": id.map(|v| v.to_string())}),
    )
    .await
    {
        return resp;
    }
    let skipped = u32::from(!inserted);
    HttpResponse::Ok().json(MaintainResp {
        inserted: u32::from(inserted),
        skipped,
        id,
        previous_id: None,
    })
}

/// POST /api/knowledge/entries/revise — 修订（追加 fk_previous 时序链）
pub async fn revise_entry(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<EntryPayload>,
) -> HttpResponse {
    let (user_id, email) = match identity(&req) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let t = match org_table(&body.table) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    if let Err(resp) = parse_parent(&body) {
        return resp;
    }
    let object_path = format!("knowledge:{}:{}", t.table, body.code);
    // 现行条目先解析（404 早于授权门——越权面的存在性不泄露）
    let current: Option<i64> = match sqlx::query_scalar(t.sql_current_by_code)
        .bind(&body.code)
        .fetch_optional(pool.get_ref())
        .await
    {
        Ok(v) => v,
        Err(e) => {
            return HttpResponse::InternalServerError()
                .json(serde_json::json!({"error": format!("knowledge revise: {e}")}))
        }
    };
    let Some(previous) = current else {
        return HttpResponse::NotFound()
            .json(serde_json::json!({"error": format!("条目不存在: {}", body.code)}));
    };
    if let Err(resp) = visibility_gate(
        pool.get_ref(),
        user_id,
        &email,
        t,
        "write",
        Some(previous),
        &object_path,
    )
    .await
    {
        return resp;
    }

    let revised = match do_revise(pool.get_ref(), t, &body).await {
        Ok(v) => v,
        Err(e) => {
            return HttpResponse::InternalServerError()
                .json(serde_json::json!({"error": format!("knowledge revise: {e}")}))
        }
    };
    let Some((new_id, previous_id)) = revised else {
        return HttpResponse::NotFound()
            .json(serde_json::json!({"error": format!("条目不存在: {}", body.code)}));
    };
    if let Err(resp) = audit(
        pool.get_ref(),
        user_id,
        &email,
        &object_path,
        "knowledge.revise",
        Decision::Permit,
        serde_json::json!({"table": t.table, "code": body.code, "id": new_id.to_string(), "previous_id": previous_id.to_string()}),
    )
    .await
    {
        return resp;
    }
    HttpResponse::Ok().json(MaintainResp {
        inserted: 1,
        skipped: 0,
        id: Some(new_id),
        previous_id: Some(previous_id),
    })
}

/// DELETE /api/knowledge/entries/{id}?table=… — 软删
pub async fn soft_delete(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
    query: web::Query<DeleteQuery>,
) -> HttpResponse {
    let (user_id, email) = match identity(&req) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let t = match org_table(&query.table) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let Ok(id) = path.parse::<i64>() else {
        return HttpResponse::BadRequest().json(serde_json::json!({"error": "invalid id"}));
    };
    let object_path = format!("knowledge:{}:{}", t.table, id);
    if let Err(resp) = visibility_gate(
        pool.get_ref(),
        user_id,
        &email,
        t,
        "delete",
        Some(id),
        &object_path,
    )
    .await
    {
        return resp;
    }

    let deleted = match do_soft_delete(pool.get_ref(), t, id).await {
        Ok(v) => v,
        Err(e) => {
            return HttpResponse::InternalServerError()
                .json(serde_json::json!({"error": format!("knowledge delete: {e}")}))
        }
    };
    if let Err(resp) = audit(
        pool.get_ref(),
        user_id,
        &email,
        &object_path,
        "knowledge.delete",
        Decision::Permit,
        serde_json::json!({"table": t.table, "id": id.to_string(), "deleted": deleted}),
    )
    .await
    {
        return resp;
    }
    if !deleted {
        return HttpResponse::NotFound().json(serde_json::json!({"error": "条目不存在"}));
    }
    HttpResponse::Ok().json(MaintainResp {
        inserted: 0,
        skipped: 0,
        id: Some(id),
        previous_id: None,
    })
}

#[derive(Debug, Deserialize)]
pub struct DeleteQuery {
    pub table: String,
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub table: String,
    pub page: Option<i32>,
    pub page_size: Option<i32>,
}

#[derive(Debug, Serialize)]
pub struct EntryRow {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub notice: Option<String>,
}

/// GET /api/knowledge/entries?table=&page=&page_size= — org 标注域条目浏览（管理页数据面）。
///
/// 信封 = `{data, total, page, page_size, total_pages}`（API_DESIGN_SPEC §2.2；page 缺省 1，
/// page_size 缺省 20 clamp 1..=100）。行级可见 fail-closed：受限集内存过滤（org 域条目量
/// 有界）；判定失败 / 不可见 ⇒ 恒定空集（与检索面同语义，不 403）。全表扫描经登记册
/// `sql_rows`（无用户输入进 SQL）。
pub async fn list_entries(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    query: web::Query<ListQuery>,
) -> HttpResponse {
    let (user_id, _) = match identity(&req) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let t = match org_table(&query.table) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let page = query.page.unwrap_or(1).max(1) as usize;
    let page_size = query.page_size.unwrap_or(20).clamp(1, 100) as usize;

    // 行可见（read）：Err / !permitted / Some(ids) 过滤；None 全可见
    let visible: Option<Vec<i64>> =
        match resolve_visible_ids(pool.get_ref(), user_id, t.table, "read").await {
            Ok(scope) if scope.permitted => scope.visible_ids,
            Ok(scope) => {
                common::telemetry::warn!(
                    "knowledge list visibility denied (fail-closed): {} ({})",
                    t.table,
                    scope.reason
                );
                Some(Vec::new())
            }
            Err(e) => {
                common::telemetry::warn!(
                    "knowledge list visibility unresolvable (fail-closed): {}: {}",
                    t.table,
                    e
                );
                Some(Vec::new())
            }
        };

    let empty = serde_json::json!({
        "data": [], "total": 0, "page": page, "page_size": page_size, "total_pages": 0
    });
    let Some(rows) = fetch_rows(pool.get_ref(), t, visible.as_deref()).await else {
        return HttpResponse::Ok().json(empty);
    };
    let total = rows.len();
    let total_pages = total.div_ceil(page_size);
    let data: Vec<EntryRow> = rows
        .into_iter()
        .skip((page - 1) * page_size)
        .take(page_size)
        .collect();
    HttpResponse::Ok().json(serde_json::json!({
        "data": data, "total": total, "page": page, "page_size": page_size, "total_pages": total_pages
    }))
}

/// 行集拉取 + 可见过滤（判定失败已在调用方折叠为空集）
async fn fetch_rows(
    pool: &PgPool,
    t: &'static KnowledgeTable,
    visible: Option<&[i64]>,
) -> Option<Vec<EntryRow>> {
    let rows = sqlx::query_as::<_, (i64, Option<String>, Option<String>)>(t.sql_rows)
        .fetch_all(pool)
        .await
        .ok()?;
    Some(
        rows.into_iter()
            .filter(|(id, _, _)| match visible {
                None => true,
                Some(ids) => ids.contains(id),
            })
            .map(|(id, code, notice)| EntryRow { id, code, notice })
            .collect(),
    )
}

// ─────────────────────────────── 测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_table_whitelist_is_registry_and_org_tagged() {
        // org 标注域放行
        assert_eq!(
            org_table("zc_id_stan-operation").unwrap().table,
            "zc_id_stan-operation"
        );
        // 登记册内但非 org 标注（公共域）⇒ 400 fail-visible
        assert!(org_table("zc_id_law-civil-article").is_err());
        assert!(org_table("zc_id_stan-fin-cas-article").is_err());
        // 登记册外 / 任意输入 ⇒ 400
        assert!(org_table("zc_id_org-institution").is_err());
        assert!(org_table("isahl.zc_id_stan-operation").is_err());
        assert!(org_table("").is_err());
    }

    fn scope(permitted: bool, ids: Option<Vec<i64>>) -> VisibleScope {
        VisibleScope {
            permitted,
            visible_ids: ids,
            reason: "test".to_string(),
        }
    }

    #[test]
    fn row_visible_fail_closed_semantics() {
        // 全可见（None）⇒ 新增与行操作均放行
        assert!(row_visible(&scope(true, None), None));
        assert!(row_visible(&scope(true, None), Some(7)));
        // 受限集：行 ∈ 集合放行；不在集合 / 空集新增 ⇒ 拒
        let ids = scope(true, Some(vec![1, 2, 3]));
        assert!(row_visible(&ids, Some(2)));
        assert!(!row_visible(&ids, Some(9)));
        assert!(row_visible(&ids, None)); // 非空可见集允许新增
        assert!(!row_visible(&scope(true, Some(vec![])), None)); // 空集 ⇒ 新增拒
                                                                 // 判定失败语义（permitted=false）⇒ 一律拒（fail-closed）
        assert!(!row_visible(&scope(false, None), None));
        assert!(!row_visible(&scope(false, None), Some(1)));
    }

    #[test]
    fn audit_subject_falls_back_when_email_empty() {
        // 默认 admin 的 email 为空 ⇒ 空 subject 会被审计层拒绝（写入成功但审计丢失 + 500）
        assert_eq!(audit_subject(42, ""), "user:42");
        assert_eq!(audit_subject(42, "   "), "user:42");
        assert_eq!(
            audit_subject(42, "isahl@aliothstudio.local"),
            "isahl@aliothstudio.local"
        );
    }
}

#[cfg(test)]
mod db_tests {
    //! 写径集成（登记册静态 SQL × 真库）：幂等 / fk_previous 时序链 / 软删。
    //! 授权门（visibility_gate）为纯 DB 判定 + NGAC 状态依赖，语义由单测
    //! （`row_visible_fail_closed_semantics`）+ ai-agent 侧同源判定既有测试承担。

    use super::*;

    const T_CODE: &str = "KM-T-MAINT-ENTRY";

    fn payload(table: &str, notice: &str) -> EntryPayload {
        EntryPayload {
            table: table.to_string(),
            code: T_CODE.to_string(),
            notice: notice.to_string(),
            comments: Some("组织知识维护通道集成测试".to_string()),
            parent_id: None,
            level: Some("enterprise".to_string()),
            jurisdiction: None,
        }
    }

    async fn cleanup(pool: &PgPool) {
        // 测试夹具字面量（与 knowledge.rs db_tests 同范式；生产码零表名字面量约束不适用于 *_test 面）
        let _ = sqlx::query(r#"DELETE FROM isahl."zc_id_stan-operation" WHERE code = $1"#)
            .bind(T_CODE)
            .execute(pool)
            .await;
    }

    #[tokio::test]
    async fn create_is_idempotent_and_revise_appends_chain() {
        let pool = common::testing::connect_test_db().await;
        cleanup(&pool).await;
        let t = knowledge_domains::by_code("zc_id_stan-operation").unwrap();

        // 新增 ⇒ inserted + id
        let (inserted, first) =
            do_create(&pool, t, &payload("zc_id_stan-operation", "v1 报销制度"))
                .await
                .expect("新增写径");
        assert!(inserted);
        let first = first.expect("新增回读现行 id");

        // 重复新增 ⇒ 幂等跳过（inserted=0，现行 id 不变）
        let (inserted2, current2) =
            do_create(&pool, t, &payload("zc_id_stan-operation", "v1 报销制度"))
                .await
                .expect("幂等新增写径");
        assert!(!inserted2);
        assert_eq!(current2, Some(first));

        // 修订 ⇒ 追加新行 fk_previous → 旧行；旧行保留（live）且新行成为链尾
        let Some((second, previous)) = do_revise(
            &pool,
            t,
            &payload("zc_id_stan-operation", "v2 报销制度（修订）"),
        )
        .await
        .expect("修订写径") else {
            panic!("现行条目应存在");
        };
        assert_eq!(previous, first);
        assert_ne!(second, first);
        let chain: i64 = sqlx::query_scalar(
            r#"SELECT fk_previous FROM isahl."zc_id_stan-operation" WHERE id = $1"#,
        )
        .bind(second)
        .fetch_one(&pool)
        .await
        .expect("修订行 fk_previous");
        assert_eq!(chain, first);
        let old_live: i64 = sqlx::query_scalar(
            r#"SELECT count(*) FROM isahl."zc_id_stan-operation" WHERE id = $1 AND deleted_at IS NULL"#,
        )
        .bind(first)
        .fetch_one(&pool)
        .await
        .expect("旧行存活查询");
        assert_eq!(old_live, 1, "修订 MUST NOT 软删/改写既有行");
        // 现行 = 链尾
        let tail: i64 = sqlx::query_scalar(t.sql_current_by_code)
            .bind(T_CODE)
            .fetch_one(&pool)
            .await
            .expect("现行链尾查询");
        assert_eq!(tail, second);

        // 软删现行 ⇒ 命中；再删 ⇒ 404 面（false）
        assert!(do_soft_delete(&pool, t, second).await.expect("软删写径"));
        assert!(!do_soft_delete(&pool, t, second).await.expect("重复软删"));

        // 修订不存在的 code ⇒ None（404 面）
        let mut missing = payload("zc_id_stan-operation", "ghost");
        missing.code = "KM-T-MAINT-MISSING".to_string();
        assert!(do_revise(&pool, t, &missing)
            .await
            .expect("修订缺失条目")
            .is_none());

        cleanup(&pool).await;
    }

    #[tokio::test]
    async fn visibility_gate_denies_and_audits_when_user_has_no_grant() {
        let pool = common::testing::connect_test_db().await;
        let t = knowledge_domains::by_code("zc_id_stan-operation").expect("登记册含 operation");
        // 非 admin、无任何 NGAC 授权的用户（test 库策略图非 bootstrap）
        let user_id: i64 = i64::MAX - 4096;
        let object_path = "knowledge:zc_id_stan-operation:KM-T-DENY-AUDIT";
        let _ = sqlx::query("DELETE FROM isahl_audit.audit_events WHERE object_path = $1")
            .bind(object_path)
            .execute(&pool)
            .await;

        let err = visibility_gate(
            &pool,
            user_id,
            "deny-test@local",
            t,
            "write",
            None,
            object_path,
        )
        .await
        .expect_err("无授权用户 MUST 被行级门拒绝");
        assert_eq!(err.status().as_u16(), 403, "拒绝语义 MUST 为 403");

        let audits: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM isahl_audit.audit_events \
             WHERE object_path = $1 AND operation = 'knowledge.maintain' AND decision = 'deny'",
        )
        .bind(object_path)
        .fetch_one(&pool)
        .await
        .expect("审计行查询");
        assert!(audits >= 1, "越权拒绝 MUST 留审计 deny 行");

        let _ = sqlx::query("DELETE FROM isahl_audit.audit_events WHERE object_path = $1")
            .bind(object_path)
            .execute(&pool)
            .await;
    }

    /// law 形态回归：未提供 jurisdiction 时 `fk_jurisdiction` 为 NULL（level 文本不落库）。
    /// 修复前 do_revise 把 level 绑进该 bigint 列 ⇒ 类型错误。夹具码显式固定，避免清理漏码残留。
    #[tokio::test]
    async fn law_create_and_revise_never_bind_level_text_into_jurisdiction() {
        const LAW_CODE: &str = "KM-T-LAW-ARTICLE";
        async fn cleanup_law(pool: &PgPool) {
            let _ = sqlx::query(
                r#"DELETE FROM isahl."zc_id_law-civil-article" WHERE code IN ($1, $2)"#,
            )
            .bind(LAW_CODE)
            .bind("KM-T-MAINT-ENTRY") // 旧版夹具码（payload() 默认值），清历史残留
            .execute(pool)
            .await;
        }

        let pool = common::testing::connect_test_db().await;
        cleanup_law(&pool).await;
        let t = knowledge_domains::by_code("zc_id_law-civil-article").expect("登记册含 law 条文表");
        assert!(t.has_parent && t.has_jurisdiction, "law 形态 flag 前提");

        // 新增：未提供 jurisdiction（level 不落库），fk_jurisdiction 恒 NULL
        let mut p = payload("zc_id_law-civil-article", "测试条文 v1");
        p.code = LAW_CODE.to_string();
        let (inserted, first) = do_create(&pool, t, &p).await.expect("law 新增写径");
        assert!(inserted);
        let first = first.expect("law 新增回读 id");
        let jurisdiction: Option<i64> = sqlx::query_scalar(
            r#"SELECT fk_jurisdiction FROM isahl."zc_id_law-civil-article" WHERE id = $1"#,
        )
        .bind(first)
        .fetch_one(&pool)
        .await
        .expect("回读 fk_jurisdiction");
        assert!(
            jurisdiction.is_none(),
            "law 新增行 fk_jurisdiction MUST 为 NULL"
        );

        // 修订：level 文本不再进入 bigint 列（修复前此处必报错）
        p.notice = "测试条文 v2".to_string();
        let (new_id, previous) = do_revise(&pool, t, &p)
            .await
            .expect("law 修订写径")
            .expect("现行条目存在");
        assert_eq!(previous, first);
        assert_ne!(new_id, first);
        let chain: Option<i64> = sqlx::query_scalar(
            r#"SELECT fk_previous FROM isahl."zc_id_law-civil-article" WHERE id = $1"#,
        )
        .bind(new_id)
        .fetch_one(&pool)
        .await
        .expect("回读 fk_previous");
        assert_eq!(chain, Some(first), "fk_previous 时序链尾 MUST 指向旧现行行");

        cleanup_law(&pool).await;
    }

    /// 法域三态：code 解析成功写入 sovereign id / 未登记 create 报错 / 缺省仍 NULL。
    #[tokio::test]
    async fn law_jurisdiction_resolves_sovereign_code_and_rejects_unknown() {
        const SOV_CODE: &str = "KM-T-SOV";
        const LAW_CODE: &str = "KM-T-LAW-JUR";
        let pool = common::testing::connect_test_db().await;
        let _ = sqlx::query(r#"DELETE FROM isahl."zc_id_law-civil-article" WHERE code = $1"#)
            .bind(LAW_CODE)
            .execute(&pool)
            .await;
        let _ = sqlx::query(r#"DELETE FROM isahl."zc_id_subj-country" WHERE code = $1"#)
            .bind(SOV_CODE)
            .execute(&pool)
            .await;
        // 夹具落**叶表** zc_id_subj-country（叶表铁律），dk_* 派生源由既有行供给（类写入契约）
        let sovereign_id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_subj-country" (notice, code, dk_scene, dk_factor, dk_function)
               SELECT $1, $2,
                 (SELECT id FROM isahl.zc_id_scene WHERE deleted_at IS NULL ORDER BY id LIMIT 1),
                 (SELECT id FROM isahl.zc_id_factor WHERE deleted_at IS NULL ORDER BY id LIMIT 1),
                 (SELECT id FROM isahl.zc_id_function WHERE deleted_at IS NULL ORDER BY id LIMIT 1)
               RETURNING id"#,
        )
        .bind("维护端点法域夹具")
        .bind(SOV_CODE)
        .fetch_one(&pool)
        .await
        .expect("插入法域夹具");

        let t = knowledge_domains::by_code("zc_id_law-civil-article").expect("登记册含 law 条文表");
        let mut p = payload("zc_id_law-civil-article", "法域条文 v1");
        p.code = LAW_CODE.to_string();
        p.jurisdiction = Some(SOV_CODE.to_string());

        // ① code 解析成功 ⇒ fk_jurisdiction = 字典 id
        let (inserted, first) = do_create(&pool, t, &p).await.expect("法域 code 可解析");
        assert!(inserted);
        let first = first.expect("回读新增 id");
        let jurisdiction: Option<i64> = sqlx::query_scalar(
            r#"SELECT fk_jurisdiction FROM isahl."zc_id_law-civil-article" WHERE id = $1"#,
        )
        .bind(first)
        .fetch_one(&pool)
        .await
        .expect("回读 fk_jurisdiction");
        assert_eq!(jurisdiction, Some(sovereign_id));

        // ② 修订沿用同一 code ⇒ 仍指向同一字典 id，链尾正确
        let (new_id, previous) = do_revise(&pool, t, &p)
            .await
            .expect("法域修订写径")
            .expect("现行条目存在");
        assert_eq!(previous, first);
        let revised_jurisdiction: Option<i64> = sqlx::query_scalar(
            r#"SELECT fk_jurisdiction FROM isahl."zc_id_law-civil-article" WHERE id = $1"#,
        )
        .bind(new_id)
        .fetch_one(&pool)
        .await
        .expect("回读修订 fk_jurisdiction");
        assert_eq!(revised_jurisdiction, Some(sovereign_id));

        // ③ 未登记 code ⇒ 报错且不落行
        let mut bad = payload("zc_id_law-civil-article", "未登记法域");
        bad.code = "KM-T-LAW-JUR-BAD".to_string();
        bad.jurisdiction = Some("KM-T-SOV-MISSING".to_string());
        assert!(
            do_create(&pool, t, &bad).await.is_err(),
            "未登记法域 MUST 报错（fail-closed）"
        );
        let ghost: Option<i64> =
            sqlx::query_scalar(r#"SELECT id FROM isahl."zc_id_law-civil-article" WHERE code = $1"#)
                .bind("KM-T-LAW-JUR-BAD")
                .fetch_optional(&pool)
                .await
                .expect("未登记条目查询");
        assert!(ghost.is_none(), "未登记法域 MUST NOT 落行");

        let _ =
            sqlx::query(r#"DELETE FROM isahl."zc_id_law-civil-article" WHERE code IN ($1, $2)"#)
                .bind(LAW_CODE)
                .bind("KM-T-LAW-JUR-BAD")
                .execute(&pool)
                .await;
        let _ = sqlx::query(r#"DELETE FROM isahl."zc_id_subj-country" WHERE code = $1"#)
            .bind(SOV_CODE)
            .execute(&pool)
            .await;
    }
}
