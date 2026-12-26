//! 登录令牌有效期（access/refresh TTL）的**运行期单源**。
//!
//! 为什么需要：TTL 此前只来自部署 env（`JWT_ACCESS_EXPIRY` / `JWT_REFRESH_EXPIRY`），
//! 运行期无法调整，管理员改值必须重启 SSO。本模块把 TTL 收口为进程内原子值：
//! - 启动：`configure(env)` 初始化；`load_from_db(pool)` 用持久化行覆盖（失败仅 WARN）。
//! - 运行期：`set(access, refresh)` 由 admin PUT 在写库成功后调用。
//! - 签发点：一律读 `access_secs()` / `refresh_secs()`，MUST NOT 再直接读 `AuthState` 字段。
//!
//! **校验分两档**（部署 env / 持久化值 MUST NOT 被管理面区间静默裁剪）：
//! - `sanity`：正整数且 `refresh > access` —— env 与 DB 载入只做该检查；越界的管理面区间
//!   仅 WARN 并按原值生效（部署者的显式意图优先）。
//! - `validate`：`sanity` + 管理面区间（[900, 86400] / [900, 604800]）——仅 admin PUT 使用。
//!
//! 持久化位置 = `isahl."zc_id_prot-env_config"` 的 `auth:token-ttl` 行（复用既有配置族，
//! 不新增 `isahl_auth` 表 / DDL）。**默认不种子**：无行时沿用 env；首次 admin PUT 才建行，
//! admin DELETE 清除行并恢复 env 默认值。

use std::sync::atomic::{AtomicI64, Ordering};

use actix_web::HttpResponse;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use super::AuthState;

/// 持久化行的 `code`。
pub const CONFIG_CODE: &str = "auth:token-ttl";

/// env 缺省值（与 `Config::jwt_access_expiry` / `jwt_refresh_expiry` 缺省一致）。
pub const DEFAULT_ACCESS_TTL_SECS: i64 = 900;
pub const DEFAULT_REFRESH_TTL_SECS: i64 = 604_800;

/// 管理面（admin PUT）合法边界；**不用于**裁剪 env / 持久化值。
pub const MIN_ACCESS_TTL_SECS: i64 = 900;
pub const MAX_ACCESS_TTL_SECS: i64 = 86_400;
pub const MIN_REFRESH_TTL_SECS: i64 = 900;
pub const MAX_REFRESH_TTL_SECS: i64 = 604_800;

static ENV_ACCESS_TTL_SECS: AtomicI64 = AtomicI64::new(DEFAULT_ACCESS_TTL_SECS);
static ENV_REFRESH_TTL_SECS: AtomicI64 = AtomicI64::new(DEFAULT_REFRESH_TTL_SECS);
static ACCESS_TTL_SECS: AtomicI64 = AtomicI64::new(DEFAULT_ACCESS_TTL_SECS);
static REFRESH_TTL_SECS: AtomicI64 = AtomicI64::new(DEFAULT_REFRESH_TTL_SECS);

/// 当前登录令牌策略（`GET /auth/me/token-policy` 与 admin GET 的响应形状）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenSettings {
    pub access_ttl_secs: i64,
    pub refresh_ttl_secs: i64,
}

/// 一次持久化写入的结果（供 admin handler 审计）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistOutcome {
    pub id: i64,
    pub created: bool,
}

fn store(access_ttl_secs: i64, refresh_ttl_secs: i64) {
    ACCESS_TTL_SECS.store(access_ttl_secs, Ordering::Relaxed);
    REFRESH_TTL_SECS.store(refresh_ttl_secs, Ordering::Relaxed);
}

/// 部署 env / 持久化值的最小合法性：正整数且 refresh 大于 access。
pub fn sanity(access_ttl_secs: i64, refresh_ttl_secs: i64) -> Result<(), String> {
    if access_ttl_secs <= 0 || refresh_ttl_secs <= 0 {
        return Err("access_ttl_secs / refresh_ttl_secs 必须为正整数".to_string());
    }
    if refresh_ttl_secs <= access_ttl_secs {
        return Err("refresh_ttl_secs 必须大于 access_ttl_secs".to_string());
    }
    Ok(())
}

/// 启动装配：以部署 env 初始化。
///
/// 只用 `sanity`；超出管理面区间时 WARN 并**按 env 原值生效**（不静默裁剪）。
/// 真正非法（非正 / refresh ≤ access）才回落平台缺省。
pub fn configure(access_ttl_secs: i64, refresh_ttl_secs: i64) {
    match sanity(access_ttl_secs, refresh_ttl_secs) {
        Ok(()) => {
            if let Err(reason) = validate(access_ttl_secs, refresh_ttl_secs) {
                log::warn!(
                    "部署 env 登录令牌 TTL 超出管理面区间（access={access_ttl_secs}, refresh={refresh_ttl_secs}）：{reason}；仍按 env 原值生效"
                );
            }
            ENV_ACCESS_TTL_SECS.store(access_ttl_secs, Ordering::Relaxed);
            ENV_REFRESH_TTL_SECS.store(refresh_ttl_secs, Ordering::Relaxed);
            store(access_ttl_secs, refresh_ttl_secs);
        }
        Err(reason) => {
            log::warn!(
                "部署 env 登录令牌 TTL 非法（access={access_ttl_secs}, refresh={refresh_ttl_secs}）：{reason}；回落缺省 {DEFAULT_ACCESS_TTL_SECS}/{DEFAULT_REFRESH_TTL_SECS}"
            );
            ENV_ACCESS_TTL_SECS.store(DEFAULT_ACCESS_TTL_SECS, Ordering::Relaxed);
            ENV_REFRESH_TTL_SECS.store(DEFAULT_REFRESH_TTL_SECS, Ordering::Relaxed);
            store(DEFAULT_ACCESS_TTL_SECS, DEFAULT_REFRESH_TTL_SECS);
        }
    }
}

/// 当前 access token 有效期（秒）。
pub fn access_secs() -> i64 {
    ACCESS_TTL_SECS.load(Ordering::Relaxed)
}

/// 当前 refresh token 有效期（秒）。
pub fn refresh_secs() -> i64 {
    REFRESH_TTL_SECS.load(Ordering::Relaxed)
}

/// 当前策略快照。
pub fn current() -> TokenSettings {
    TokenSettings {
        access_ttl_secs: access_secs(),
        refresh_ttl_secs: refresh_secs(),
    }
}

/// `PUT /api/admin/token-settings` 入参。
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct UpdateTokenSettings {
    pub access_ttl_secs: i64,
    pub refresh_ttl_secs: i64,
}

/// 管理面校验：`sanity` + 管理面区间。仅 admin PUT 使用。
pub fn validate(access_ttl_secs: i64, refresh_ttl_secs: i64) -> Result<(), String> {
    sanity(access_ttl_secs, refresh_ttl_secs)?;
    if !(MIN_ACCESS_TTL_SECS..=MAX_ACCESS_TTL_SECS).contains(&access_ttl_secs) {
        return Err(format!(
            "access_ttl_secs 必须在 [{MIN_ACCESS_TTL_SECS}, {MAX_ACCESS_TTL_SECS}] 内"
        ));
    }
    if !(MIN_REFRESH_TTL_SECS..=MAX_REFRESH_TTL_SECS).contains(&refresh_ttl_secs) {
        return Err(format!(
            "refresh_ttl_secs 必须在 [{MIN_REFRESH_TTL_SECS}, {MAX_REFRESH_TTL_SECS}] 内"
        ));
    }
    Ok(())
}

/// 管理面写入口（仅 admin PUT 在**写库成功后**调用）。
pub fn set(access_ttl_secs: i64, refresh_ttl_secs: i64) -> Result<(), String> {
    validate(access_ttl_secs, refresh_ttl_secs)?;
    store(access_ttl_secs, refresh_ttl_secs);
    Ok(())
}

/// 恢复部署 env 默认值（admin DELETE 清行后调用）。
pub fn reset_to_env() {
    store(
        ENV_ACCESS_TTL_SECS.load(Ordering::Relaxed),
        ENV_REFRESH_TTL_SECS.load(Ordering::Relaxed),
    );
}

/// 从持久化行载入（启动期调用）。
///
/// 只用 `sanity`；超出管理面区间时 WARN 并**按持久化值生效**。解析失败 / 缺键 / 非法值
/// ⇒ 保留当前值并 WARN。
pub async fn load_from_db(pool: &PgPool) {
    match common::platform_config::get_json(pool, CONFIG_CODE).await {
        Ok(Some(settings)) => {
            let access = settings
                .get("access_ttl_secs")
                .and_then(serde_json::Value::as_i64);
            let refresh = settings
                .get("refresh_ttl_secs")
                .and_then(serde_json::Value::as_i64);
            match (access, refresh) {
                (Some(access), Some(refresh)) => {
                    if let Err(reason) = sanity(access, refresh) {
                        log::warn!(
                            "持久化登录令牌 TTL 非法（access={access}, refresh={refresh}）：{reason}；保留当前值"
                        );
                        return;
                    }
                    if let Err(reason) = validate(access, refresh) {
                        log::warn!(
                            "持久化登录令牌 TTL 超出管理面区间（access={access}, refresh={refresh}）：{reason}；仍按持久化值生效"
                        );
                    }
                    store(access, refresh);
                    log::info!(
                        "登录令牌 TTL 已从持久化配置载入：access={access}s refresh={refresh}s"
                    );
                }
                _ => log::warn!(
                    "持久化登录令牌配置缺少 access_ttl_secs/refresh_ttl_secs：{settings}；保留当前值"
                ),
            }
        }
        Ok(None) => log::info!(
            "未发现持久化登录令牌配置（{CONFIG_CODE}），沿用部署 env 默认值 {}/{}s",
            access_secs(),
            refresh_secs()
        ),
        Err(e) => log::warn!("读取持久化登录令牌配置失败：{e}；沿用当前值"),
    }
}

/// 写持久化行（UPDATE → 0 行时 INSERT；id 用表默认值，不硬编码）。
pub async fn persist(
    pool: &PgPool,
    actor_id: i64,
    access_ttl_secs: i64,
    refresh_ttl_secs: i64,
) -> Result<PersistOutcome, sqlx::Error> {
    let updated = sqlx::query(
        r#"UPDATE isahl."zc_id_prot-env_config"
              SET settings = jsonb_set(
                    jsonb_set(
                      jsonb_set(COALESCE(settings, '{}'::jsonb), '{provider}', '"platform"'::jsonb, true),
                      '{access_ttl_secs}', to_jsonb($1::bigint), true
                    ),
                    '{refresh_ttl_secs}', to_jsonb($2::bigint), true
                  ),
                  created_by_id = COALESCE(created_by_id, $4),
                  updated_by_id = $4,
                  deleted_at = NULL,
                  updated_at = NOW()
            WHERE code = $3"#,
    )
    .bind(access_ttl_secs)
    .bind(refresh_ttl_secs)
    .bind(CONFIG_CODE)
    .bind(actor_id)
    .execute(pool)
    .await?;

    if updated.rows_affected() > 0 {
        let id: i64 = sqlx::query_scalar(
            r#"SELECT id FROM isahl."zc_id_prot-env_config"
                WHERE code = $1 AND deleted_at IS NULL
                ORDER BY id DESC LIMIT 1"#,
        )
        .bind(CONFIG_CODE)
        .fetch_one(pool)
        .await?;
        return Ok(PersistOutcome { id, created: false });
    }

    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_prot-env_config"
             (notice, code, settings, created_by_id, updated_by_id, dk_scene, dk_factor, dk_function)
           VALUES (
             '登录令牌有效期',
             $1,
             jsonb_build_object(
               'provider', 'platform',
               'access_ttl_secs', $2::bigint,
               'refresh_ttl_secs', $3::bigint
             ),
             $4,
             $4,
             (SELECT id FROM isahl.zc_id_scene WHERE code = 'JE' AND deleted_at IS NULL),
             (SELECT id FROM isahl.zc_id_factor WHERE code = 'GEC' AND deleted_at IS NULL),
             (SELECT id FROM isahl.zc_id_function WHERE code = '↑_DA' AND deleted_at IS NULL)
           )
           RETURNING id"#,
    )
    .bind(CONFIG_CODE)
    .bind(access_ttl_secs)
    .bind(refresh_ttl_secs)
    .bind(actor_id)
    .fetch_one(pool)
    .await?;
    Ok(PersistOutcome { id, created: true })
}

/// 清除持久化行（软删）；返回受影响行数。admin DELETE 用。
///
/// `updated_by_id` MUST 回填操作者（与 PUT 路径同口径，审计可追是谁删除）。
pub async fn clear_persisted(pool: &PgPool, actor_id: i64) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        r#"UPDATE isahl."zc_id_prot-env_config"
              SET deleted_at = NOW(), updated_by_id = $2, updated_at = NOW()
            WHERE code = $1 AND deleted_at IS NULL"#,
    )
    .bind(CONFIG_CODE)
    .bind(actor_id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// `GET /auth/me/token-policy` —— 已登录用户读取当前令牌策略（不返回令牌内容）。
///
/// 显式再验一次凭据：本端点挂在公开前缀 `/auth/*` 下，若宿主 public matcher 误配，
/// 中间件不会兜底；handler 内自证登录态（`extract_user_id` 同时执行 CSRF 自检）。
pub async fn policy_handler(
    req: actix_web::HttpRequest,
    state: actix_web::web::Data<AuthState>,
) -> HttpResponse {
    if let Err(resp) = super::extract_user_id(&req, state.get_ref()) {
        return resp;
    }
    HttpResponse::Ok().json(current())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanity_accepts_positive_ordered_values() {
        assert!(sanity(DEFAULT_ACCESS_TTL_SECS, DEFAULT_REFRESH_TTL_SECS).is_ok());
        // 部署 env 可超出管理面区间：sanity 只要求正整数 + refresh > access。
        assert!(sanity(86_400, 6_048_000).is_ok());
    }

    #[test]
    fn sanity_rejects_non_positive_and_inverted() {
        assert!(sanity(0, DEFAULT_REFRESH_TTL_SECS).is_err());
        assert!(sanity(DEFAULT_ACCESS_TTL_SECS, 0).is_err());
        assert!(sanity(1800, 1800).is_err());
        assert!(sanity(1800, 900).is_err());
    }

    #[test]
    fn admin_validate_accepts_defaults_and_bounds() {
        assert!(validate(DEFAULT_ACCESS_TTL_SECS, DEFAULT_REFRESH_TTL_SECS).is_ok());
        assert!(validate(MIN_ACCESS_TTL_SECS, MIN_REFRESH_TTL_SECS + 1).is_ok());
        assert!(validate(MAX_ACCESS_TTL_SECS, MAX_REFRESH_TTL_SECS).is_ok());
    }

    #[test]
    fn admin_validate_rejects_out_of_range_and_inverted() {
        assert!(validate(MIN_ACCESS_TTL_SECS - 1, DEFAULT_REFRESH_TTL_SECS).is_err());
        assert!(validate(MAX_ACCESS_TTL_SECS + 1, DEFAULT_REFRESH_TTL_SECS).is_err());
        assert!(validate(DEFAULT_ACCESS_TTL_SECS, MIN_REFRESH_TTL_SECS - 1).is_err());
        assert!(validate(DEFAULT_ACCESS_TTL_SECS, MAX_REFRESH_TTL_SECS + 1).is_err());
        assert!(validate(1800, 1800).is_err());
        assert!(validate(1800, 900).is_err());
        // env 常见值（86400 / 6048000）不是管理面可写值，但 sanity 允许。
        assert!(validate(86_400, 6_048_000).is_err());
    }

    #[test]
    fn set_is_atomic_after_validation() {
        // 串行化：本测试内的 set 会被其他并行测试读；只断言自身写入的值可读回。
        let access = 1800;
        let refresh = MAX_REFRESH_TTL_SECS;
        set(access, refresh).expect("合法值应写入");
        let snapshot = current();
        assert_eq!(snapshot.access_ttl_secs, access);
        assert_eq!(snapshot.refresh_ttl_secs, refresh);
        // 非法值不改变现状
        assert!(set(0, refresh).is_err());
        assert_eq!(current(), snapshot);
    }
}
