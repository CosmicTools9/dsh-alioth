//! 登录/登出/刷新/MFA/me 核心 handler 与路由注册（自原 login.rs 纯拆分，零行为变化）。

use actix_web::{web, HttpRequest, HttpResponse};
use chrono::Utc;
use sqlx::PgPool;

use crate::config::Config;

use super::tokens::{
    is_valid_refresh_token, record_failed_login, reset_failed_login, revoke_refresh_token,
    store_refresh_token,
};
use super::{
    get_client_ip, get_user_agent, list_sessions, revoke_other_sessions, revoke_session, AuthError,
    LoginCandidate, LoginRequest, LoginResponse, MfaLoginRequest, MfaLoginResponse,
    RefreshResponse,
};
use crate::auth::{
    crypto::decode_secret,
    identifier::{resolve_candidate_ids, IdentifierColumn},
    jwt::{
        self, access_cookie_name, attach_csrf_cookie, clear_access_cookie, clear_csrf_cookie,
        clear_refresh_cookie, decode_token_any, encode_access_token, encode_refresh_token,
        refresh_cookie_name, set_access_cookie, set_refresh_cookie, Claims,
    },
    mfa::verify_totp_code,
    password::verify_password_async,
    session::{CreateSessionRequest, SessionManager},
    AuthState,
};
use crate::ngac::pdp::{ancestor_closure, evaluate_conditions, ConditionContext};

// 认证 cookie 应用作用域（isolate-auth-cookie-scope）单一实现 =
// `common::csrf::cookie_scope`（读取并校验 `x-auth-cookie-scope`；CSRF 校验侧
// 使用同一函数，MUST NOT 在此另立私有副本）。
use common::csrf::cookie_scope;

/// 登录状态门禁（login 与微信小程序一键登录同一口径）：
/// 返回 Some(响应) = 拦截；None = 放行。active 正常放行；rejected = 驳回暂不授权
/// 但放行登录（前端展示驳回态；无业务授权由「未挂 employee UA」天然保证）。
pub(crate) fn status_gate_error(user_status: Option<&str>) -> Option<HttpResponse> {
    match user_status {
        Some("active") => None,
        Some("pending") => Some(HttpResponse::Forbidden().json(AuthError {
            error: "IDENTITY_REQUIRED".to_string(),
        })),
        Some("identity_submitted") => Some(HttpResponse::Forbidden().json(AuthError {
            error: "IDENTITY_UNDER_REVIEW".to_string(),
        })),
        Some("identity_verified") | Some("pending_approval") => {
            Some(HttpResponse::Forbidden().json(AuthError {
                error: "APPROVAL_PENDING".to_string(),
            }))
        }
        Some("rejected") => None,
        _ => Some(HttpResponse::Forbidden().json(AuthError {
            error: "ACCOUNT_INACTIVE".to_string(),
        })),
    }
}

/// 登录态签发（无 MFA 路径）——`login()` 与微信小程序一键登录共用：
/// 建会话（sid 绑 JWT，Gateway PEP 据此实现登出即时失效）→ 签 access/refresh（ES256）
/// → refresh 落库（轮换）→ 写 cookie（`x-auth-cookie-scope` 隔离）。
pub(crate) async fn issue_login_response(
    pool: &PgPool,
    state: &AuthState,
    req: &HttpRequest,
    user_id: i64,
) -> HttpResponse {
    let session_manager = SessionManager::new(pool.clone());
    let session = match session_manager
        .create_session(CreateSessionRequest {
            user_id,
            ip_address: get_client_ip(req),
            user_agent: get_user_agent(req),
            ..Default::default()
        })
        .await
    {
        Ok(s) => s,
        Err(e) => {
            log::error!("Failed to create session: {}", e);
            return HttpResponse::InternalServerError().json(AuthError {
                error: "Failed to create session".to_string(),
            });
        }
    };

    let mut claims = Claims::with_expiry_seconds(
        &user_id.to_string(),
        "",
        false,
        crate::auth::token_ttl::access_secs(),
    );
    // 绑定 SSO 会话，供 Gateway PEP 实现登出即时失效
    claims.sid = session.session_token.clone();

    let access_token = match encode_access_token(&claims, &state.jwt_private_key) {
        Ok(t) => t,
        Err(_) => {
            return HttpResponse::InternalServerError().json(AuthError {
                error: "Failed to generate token".to_string(),
            })
        }
    };
    let refresh_token = match encode_refresh_token(
        &claims,
        &state.jwt_private_key,
        crate::auth::token_ttl::refresh_secs(),
    ) {
        Ok(t) => t,
        Err(_) => {
            return HttpResponse::InternalServerError().json(AuthError {
                error: "Failed to generate refresh token".to_string(),
            })
        }
    };

    use chrono::TimeDelta;
    let expires_at = Utc::now() + TimeDelta::seconds(crate::auth::token_ttl::refresh_secs());
    if let Err(e) = store_refresh_token(pool, user_id, &refresh_token, expires_at).await {
        log::error!("Failed to store refresh token: {}", e);
    }

    let response = HttpResponse::Ok().json(LoginResponse {
        access_token: Some(access_token.clone()),
        refresh_token: Some(refresh_token.clone()),
        mfa_required: false,
        message: Some("Login successful".to_string()),
        session_id: Some(session.session_token.clone()),
        username_selection_required: false,
        candidates: Vec::new(),
    });
    let response = set_access_cookie(
        response,
        &access_token,
        crate::auth::token_ttl::access_secs(),
        cookie_scope(req).as_deref(),
    );
    let response = set_refresh_cookie(
        response,
        &refresh_token,
        crate::auth::token_ttl::refresh_secs(),
        cookie_scope(req).as_deref(),
    );
    attach_csrf_cookie(response, cookie_scope(req).as_deref())
}

/// 标识歧义候选数与密码校验上限（allow-duplicate-email-accounts）：
/// 超过即按无效凭据处理，避免单请求触发无界 Argon2 校验（DoS 面）。
const MAX_AMBIGUOUS_CANDIDATES: usize = 20;

/// 多账号共享标识（email/phone）时的**择账号挑战**。
///
/// 语义（用户裁决 2026-09-23）：逐个候选校验密码 —— 全部不匹配 MUST 返回 401 且
/// **不改动任何候选的失败计数**（否则攻击者可用错误密码跨账号锁死同标识全部账号）；
/// 至少一个匹配 MUST 返回 200 挑战（`username_selection_required` + 该标识全部候选的
/// username），且 MUST NOT 签发令牌 / 建立会话 / 写认证 cookie。客户端选定账号后以该
/// username 重新提交登录，走单账号路径完成锁定与 MFA 判定。
async fn multi_account_challenge(
    pool: &PgPool,
    candidates: &[i64],
    password: &str,
) -> HttpResponse {
    if candidates.len() > MAX_AMBIGUOUS_CANDIDATES {
        log::warn!(
            "标识命中 {} 个候选，超过校验上限 {}，按无效凭据处理",
            candidates.len(),
            MAX_AMBIGUOUS_CANDIDATES
        );
        return HttpResponse::Unauthorized().json(AuthError {
            error: "Invalid credentials".to_string(),
        });
    }

    let rows = match sqlx::query_as::<
        _,
        (
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<chrono::DateTime<chrono::Utc>>,
        ),
    >(
        "SELECT id, username, display_name, password_hash, locked_until \
         FROM isahl_auth.auth_users WHERE id = ANY($1) ORDER BY id",
    )
    .bind(candidates)
    .fetch_all(pool)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            log::error!("Database error during multi-account login: {}", e);
            return HttpResponse::InternalServerError().json(AuthError {
                error: format!("Login failed: {}", e),
            });
        }
    };

    let now = Utc::now();
    let mut matched = false;
    let mut locked_count = 0usize;
    for (_, _, _, password_hash, locked_until) in &rows {
        if let Some(locked) = locked_until {
            if *locked > now {
                locked_count += 1;
                continue;
            }
        }
        if let Some(hash) = password_hash {
            if matches!(
                verify_password_async(password.to_string(), hash.clone()).await,
                Ok(Some(_))
            ) {
                matched = true;
                break;
            }
        }
    }

    if !matched {
        // 全部候选均锁定 → 沿用单账号路径的 423 语义；否则 401（不增任何候选计数）
        if locked_count == rows.len() && !rows.is_empty() {
            return HttpResponse::Locked().json(AuthError {
                error: "ACCOUNT_LOCKED: account is temporarily locked, retry later".to_string(),
            });
        }
        return HttpResponse::Unauthorized().json(AuthError {
            error: "Invalid credentials".to_string(),
        });
    }

    HttpResponse::Ok().json(LoginResponse {
        access_token: None,
        refresh_token: None,
        mfa_required: false,
        message: Some("请选择登录账号".to_string()),
        session_id: None,
        username_selection_required: true,
        candidates: rows
            .iter()
            .map(|(_, username, display_name, _, _)| LoginCandidate {
                username: username.clone().unwrap_or_default(),
                display_name: display_name.clone(),
            })
            .collect(),
    })
}

/// 唯一 email 匹配的账号 id（无匹配或**多匹配** → None；多匹配记 warn）。
/// 供 MFA 完成步在无 pending 会话时回落使用（allow-duplicate-email-accounts）：
/// 多匹配时 MUST NOT 任取一行。
async fn resolve_unique_email_user(pool: &PgPool, email: &str) -> Option<i64> {
    match resolve_candidate_ids(pool, IdentifierColumn::Email, email).await {
        Ok(ids) if ids.len() == 1 => Some(ids[0]),
        Ok(ids) => {
            if ids.len() > 1 {
                log::warn!(
                    "MFA 完成步：email 命中 {} 个账号，无法唯一定位（应改用 username 登录）",
                    ids.len()
                );
            }
            None
        }
        Err(e) => {
            log::error!("MFA 完成步：候选解析失败：{}", e);
            None
        }
    }
}

/// Login with email and password
pub async fn login(
    pool: web::Data<PgPool>,
    state: web::Data<AuthState>,
    req: HttpRequest,
    body: web::Json<LoginRequest>,
) -> HttpResponse {
    // 标识判别 + 候选解析（allow-duplicate-email-accounts）：email/phone 可命中多个账号，
    // username 为唯一身份基点（≤1）。候选解析唯一实现 = auth::identifier（禁本地第二份）
    let identifier = &body.identifier;
    let column = IdentifierColumn::detect(identifier);
    log::debug!("Login attempt with {:?}: {}", column, identifier);

    let candidates = match resolve_candidate_ids(pool.get_ref(), column, identifier).await {
        Ok(ids) => ids,
        Err(e) => {
            log::error!("Database error during login: {}", e);
            return HttpResponse::InternalServerError().json(AuthError {
                error: format!("Login failed: {}", e),
            });
        }
    };

    if candidates.is_empty() {
        return HttpResponse::Unauthorized().json(AuthError {
            error: "Invalid credentials".to_string(),
        });
    }

    // 标识歧义（≥2 个账号共享该标识）：择账号挑战（MUST NOT 任取一行）
    if candidates.len() > 1 {
        return multi_account_challenge(pool.get_ref(), &candidates, &body.password).await;
    }

    // 单账号路径：取该账号（含锁定计数 — SECURITY_SPEC §5）
    let user_result = sqlx::query_as::<
        _,
        (
            i64,
            Option<String>,
            bool,
            Option<String>,
            i32,
            Option<chrono::DateTime<chrono::Utc>>,
        ),
    >(
        "SELECT id, password_hash, COALESCE(mfa_enabled, false), mfa_secret, \
         COALESCE(failed_login_attempts, 0), locked_until \
         FROM isahl_auth.auth_users WHERE id = $1",
    )
    .bind(candidates[0])
    .fetch_optional(pool.get_ref())
    .await;

    let user = match user_result {
        Ok(Some(u)) => u,
        Ok(None) => {
            return HttpResponse::Unauthorized().json(AuthError {
                error: "Invalid credentials".to_string(),
            })
        }
        Err(e) => {
            log::error!("Database error during login: {}", e);
            return HttpResponse::InternalServerError().json(AuthError {
                error: format!("Login failed: {}", e),
            });
        }
    };

    let (user_id_i64, password_hash_opt, mfa_enabled, _mfa_secret, failed_attempts, locked_until) =
        user;

    // Account lockout check (SECURITY_SPEC §5): reject while locked, reporting remaining time.
    // Once `locked_until` has passed the lock is cleared and the failure counter reset, so the
    // user regains a full 5-attempt budget (auto-unlock-after-expiry).
    if let Some(locked) = locked_until {
        if locked > Utc::now() {
            let remaining = (locked - Utc::now()).num_minutes().max(0);
            return HttpResponse::Locked().json(AuthError {
                error: format!(
                    "ACCOUNT_LOCKED: account is temporarily locked, retry after {} minutes",
                    remaining
                ),
            });
        }
        // Lock expired: clear stale lock + counter before proceeding.
        reset_failed_login(pool.get_ref(), user_id_i64).await;
    }

    // Check if user has a password set
    let password_hash = match password_hash_opt {
        Some(h) => h,
        None => {
            log::warn!(
                "Login attempt for user {} without password_hash set",
                user_id_i64
            );
            // Count as a failed attempt (brute-force protection on orphaned accounts)
            record_failed_login(pool.get_ref(), user_id_i64, failed_attempts).await;
            return HttpResponse::Unauthorized().json(AuthError {
                error: "Invalid credentials".to_string(),
            });
        }
    };

    // User ID is already BIGINT

    // Verify password (offload CPU-intensive Argon2 to blocking pool)
    let new_hash = match verify_password_async(body.password.clone(), password_hash.clone()).await {
        Ok(Some(hash)) => hash,
        _ => {
            // Failed credential → increment counter, lock after threshold (SECURITY_SPEC §5)
            record_failed_login(pool.get_ref(), user_id_i64, failed_attempts).await;
            return HttpResponse::Unauthorized().json(AuthError {
                error: "Invalid credentials".to_string(),
            });
        }
    };

    // If hash was migrated, write the new standard hash back to DB
    if new_hash != password_hash {
        if let Err(e) = sqlx::query(
            "UPDATE isahl_auth.auth_users SET password_hash = $1, updated_at = NOW() WHERE id = $2",
        )
        .bind(&new_hash)
        .bind(user_id_i64)
        .execute(pool.get_ref())
        .await
        {
            log::warn!(
                "Password hash migration failed for user {}: {}",
                user_id_i64,
                e
            );
            // Non-fatal: login proceeds even if the update fails
        } else {
            log::info!(
                "Password hash migrated to standard argon2id for user {}",
                user_id_i64
            );
        }
    }

    // Successful credential verification — clear lockout state (SECURITY_SPEC §5)
    reset_failed_login(pool.get_ref(), user_id_i64).await;

    // Check user status before proceeding
    let user_status: Option<String> =
        sqlx::query_scalar("SELECT status::text FROM isahl_auth.auth_users WHERE id = $1")
            .bind(user_id_i64)
            .fetch_optional(pool.get_ref())
            .await
            .unwrap_or(None);

    // 状态门禁（与微信小程序一键登录共享同一实现 status_gate_error）
    if let Some(resp) = status_gate_error(user_status.as_deref()) {
        return resp;
    }

    // If MFA is enabled, return mfa_required=true
    if mfa_enabled {
        // Create a pending session for MFA verification
        let session_manager = SessionManager::new(pool.get_ref().clone());
        let session = match session_manager
            .create_session(CreateSessionRequest {
                user_id: user_id_i64,
                ip_address: get_client_ip(&req),
                user_agent: get_user_agent(&req),
                ..Default::default()
            })
            .await
        {
            Ok(s) => s,
            Err(e) => {
                log::error!("Failed to create session: {}", e);
                return HttpResponse::InternalServerError().json(AuthError {
                    error: "Failed to create session".to_string(),
                });
            }
        };

        return HttpResponse::Ok().json(LoginResponse {
            access_token: None,
            refresh_token: None,
            mfa_required: true,
            message: Some("MFA verification required".to_string()),
            session_id: Some(session.session_token),
            username_selection_required: false,
            candidates: Vec::new(),
        });
    }

    // No MFA - create session and issue tokens immediately（共享实现：
    // 与微信小程序一键登录同一签发段，禁第二份）
    issue_login_response(pool.get_ref(), state.get_ref(), &req, user_id_i64).await
}

/// 邮箱验证码登录请求（add-password-reset-and-auth-fixes D3）
#[derive(serde::Deserialize)]
pub struct EmailCodeLoginRequest {
    pub email: String,
    pub code: String,
}

/// Login with email verification code
///
/// 核验 = email.rs 验证码契约内联（purpose='login'、最新一条、未过期、未用 → 匹配后标 verified）
/// ——不经 /verify-code 两步，避免核验与登录间的竞态窗口。账号解析 MUST 唯一（email 多账号
/// 拒绝并提示密码登录择账号，不为验证码登录发明新交互）；失败计入 failed_login_attempts
/// （SECURITY_SPEC §5 同一锁定语义）；MFA 启用用户拒绝直通（提示密码登录走 mfa 挑战）；
/// 状态门禁与密码登录共享 status_gate_error。
pub async fn login_email_code(
    pool: web::Data<PgPool>,
    config: web::Data<Config>,
    state: web::Data<AuthState>,
    req: HttpRequest,
    body: web::Json<EmailCodeLoginRequest>,
) -> HttpResponse {
    // 部署级门禁（fail-closed，与 send-code(purpose=login) 同一开关）：
    // 关闭时 MUST NOT 签发会话——即使库中存在有效 purpose=login 验证码。
    if !config.email_code_login_enabled {
        log::warn!("邮箱验证码登录被拒：未启用（SSO_EMAIL_CODE_LOGIN）");
        return HttpResponse::Forbidden().json(AuthError {
            error: "EMAIL_CODE_LOGIN_DISABLED".to_string(),
        });
    }

    let candidates =
        match resolve_candidate_ids(pool.get_ref(), IdentifierColumn::Email, &body.email).await {
            Ok(ids) => ids,
            Err(e) => {
                log::error!("Database error during email-code login: {}", e);
                return HttpResponse::InternalServerError().json(AuthError {
                    error: format!("Login failed: {}", e),
                });
            }
        };

    if candidates.is_empty() {
        return HttpResponse::Unauthorized().json(AuthError {
            error: "Invalid credentials".to_string(),
        });
    }
    if candidates.len() > 1 {
        return HttpResponse::BadRequest().json(AuthError {
            error: "该邮箱绑定多个账号，请使用密码登录并选择账号".to_string(),
        });
    }

    let user_result = sqlx::query_as::<_, (i64, bool, i32, Option<chrono::DateTime<chrono::Utc>>)>(
        "SELECT id, COALESCE(mfa_enabled, false), \
         COALESCE(failed_login_attempts, 0), locked_until \
         FROM isahl_auth.auth_users WHERE id = $1",
    )
    .bind(candidates[0])
    .fetch_optional(pool.get_ref())
    .await;

    let (user_id_i64, mfa_enabled, failed_attempts, locked_until) = match user_result {
        Ok(Some(u)) => u,
        Ok(None) => {
            return HttpResponse::Unauthorized().json(AuthError {
                error: "Invalid credentials".to_string(),
            })
        }
        Err(e) => {
            log::error!("Database error during email-code login: {}", e);
            return HttpResponse::InternalServerError().json(AuthError {
                error: format!("Login failed: {}", e),
            });
        }
    };

    // Account lockout check（与密码登录同一语义：锁定中拒绝；过期锁自清并复位计数）
    if let Some(locked) = locked_until {
        if locked > Utc::now() {
            let remaining = (locked - Utc::now()).num_minutes().max(0);
            return HttpResponse::Locked().json(AuthError {
                error: format!(
                    "ACCOUNT_LOCKED: account is temporarily locked, retry after {} minutes",
                    remaining
                ),
            });
        }
        reset_failed_login(pool.get_ref(), user_id_i64).await;
    }

    // 核验验证码（purpose='login' 内联核验 + 原子标已用）
    let code_row = sqlx::query_as::<_, (i64, String, bool)>(
        r#"
        SELECT id, code, verified
        FROM isahl_auth.auth_email_verifications
        WHERE email = $1
          AND purpose = 'login'
          AND expires_at > NOW()
        ORDER BY created_at DESC
        LIMIT 1
        "#,
    )
    .bind(&body.email)
    .fetch_optional(pool.get_ref())
    .await;

    match code_row {
        Ok(Some((verification_id, stored_code, verified))) => {
            if verified || stored_code != body.code {
                record_failed_login(pool.get_ref(), user_id_i64, failed_attempts).await;
                return HttpResponse::Unauthorized().json(AuthError {
                    error: "Invalid credentials".to_string(),
                });
            }
            if let Err(e) = sqlx::query(
                "UPDATE isahl_auth.auth_email_verifications SET verified = TRUE, updated_at = NOW() WHERE id = $1",
            )
            .bind(verification_id)
            .execute(pool.get_ref())
            .await
            {
                log::error!("Failed to mark login code as verified: {}", e);
                return HttpResponse::InternalServerError().json(AuthError {
                    error: "Internal server error".to_string(),
                });
            }
        }
        Ok(None) => {
            record_failed_login(pool.get_ref(), user_id_i64, failed_attempts).await;
            return HttpResponse::Unauthorized().json(AuthError {
                error: "Invalid credentials".to_string(),
            });
        }
        Err(e) => {
            log::error!("Failed to query login verification code: {}", e);
            return HttpResponse::InternalServerError().json(AuthError {
                error: "Internal server error".to_string(),
            });
        }
    }

    // 核验通过 — 清锁定计数
    reset_failed_login(pool.get_ref(), user_id_i64).await;

    // 状态门禁（与密码登录共享同一实现）
    let user_status: Option<String> =
        sqlx::query_scalar("SELECT status::text FROM isahl_auth.auth_users WHERE id = $1")
            .bind(user_id_i64)
            .fetch_optional(pool.get_ref())
            .await
            .unwrap_or(None);
    if let Some(resp) = status_gate_error(user_status.as_deref()) {
        return resp;
    }

    // MFA 启用用户拒绝验证码直通——提示密码登录走 mfa 挑战（design D3 v1 取舍）
    if mfa_enabled {
        return HttpResponse::Forbidden().json(AuthError {
            error: "该账号已启用 MFA，请使用密码登录".to_string(),
        });
    }

    // 会话签发（与密码登录/微信小程序同一签发段，禁第二份）
    issue_login_response(pool.get_ref(), state.get_ref(), &req, user_id_i64).await
}

/// Complete login with MFA code
pub async fn login_mfa(
    pool: web::Data<PgPool>,
    state: web::Data<AuthState>,
    req: HttpRequest,
    body: web::Json<MfaLoginRequest>,
) -> HttpResponse {
    // 账号解析（allow-duplicate-email-accounts）：MFA 完成步 MUST NOT 按 email 任取一行 ——
    // email 可属多个账号（原 `WHERE email = $1` + fetch_optional 会校验到任意账号）。
    // 优先按挑战步签发的 pending 会话定账号；无会话时回落「唯一」email 匹配，多匹配即拒绝。
    let resolved_user_id: Option<i64> = match body.session_id.as_deref() {
        Some(sid) if !sid.is_empty() => {
            let session_manager = SessionManager::new(pool.get_ref().clone());
            match session_manager.validate_session(sid).await {
                Ok(s) => Some(s.user_id),
                Err(e) => {
                    log::warn!("MFA 完成步：会话无效（{}），回落 email 解析", e);
                    resolve_unique_email_user(pool.get_ref(), &body.email).await
                }
            }
        }
        _ => resolve_unique_email_user(pool.get_ref(), &body.email).await,
    };

    let Some(user_id_i64) = resolved_user_id else {
        return HttpResponse::Unauthorized().json(AuthError {
            error: "User not found or MFA not enabled".to_string(),
        });
    };

    // Fetch MFA secret for that account
    let encrypted_secret: Option<String> = sqlx::query_scalar(
        "SELECT mfa_secret FROM isahl_auth.auth_users \
         WHERE id = $1 AND mfa_enabled = true AND mfa_secret IS NOT NULL",
    )
    .bind(user_id_i64)
    .fetch_optional(pool.get_ref())
    .await
    .unwrap_or(None);

    let Some(encrypted_secret) = encrypted_secret else {
        return HttpResponse::Unauthorized().json(AuthError {
            error: "User not found or MFA not enabled".to_string(),
        });
    };
    let user_id = user_id_i64.to_string();

    // 还原 base32 字符串：支持 enc: 前缀密文（新）与旧明文 base32（迁移期兼容）。
    let base32_secret = match decode_secret(&state.encryption_key, &encrypted_secret) {
        Ok(s) => s,
        Err(e) => {
            log::error!("MFA login: failed to decode stored secret: {}", e);
            return HttpResponse::Unauthorized().json(AuthError {
                error: "Invalid MFA secret".to_string(),
            });
        }
    };

    // Decrypt MFA secret
    let secret_bytes = match base32::RFC4648_NOPAD.decode(&base32_secret) {
        Ok(s) => s,
        Err(_) => {
            return HttpResponse::Unauthorized().json(AuthError {
                error: "Invalid MFA secret".to_string(),
            })
        }
    };

    // Verify TOTP code
    if !verify_totp_code(&secret_bytes, &body.code) {
        return HttpResponse::Unauthorized().json(AuthError {
            error: "Invalid MFA code".to_string(),
        });
    }

    // MFA verified —— 先解析/创建会话（fix-sso-noauth-removal：token 必须绑 sid，
    // 此前 claims 先于 session 签发导致 sid 恒空、登出对 token 无效）
    let session_manager = SessionManager::new(pool.get_ref().clone());
    let session_token = if let Some(ref session_id) = body.session_id {
        // Validate existing session
        match session_manager.validate_session(session_id).await {
            Ok(session) => {
                if session.user_id.to_string() != user_id {
                    return HttpResponse::Unauthorized().json(AuthError {
                        error: "Session mismatch".to_string(),
                    });
                }
                session.session_token
            }
            Err(_) => {
                // Session invalid, create new one
                match session_manager
                    .create_session(CreateSessionRequest {
                        user_id: user_id.parse().unwrap(),
                        ip_address: get_client_ip(&req),
                        user_agent: get_user_agent(&req),
                        ..Default::default()
                    })
                    .await
                {
                    Ok(s) => s.session_token,
                    Err(e) => {
                        log::error!("Failed to create session: {}", e);
                        return HttpResponse::InternalServerError().json(AuthError {
                            error: "Failed to create session".to_string(),
                        });
                    }
                }
            }
        }
    } else {
        // Create new session
        match session_manager
            .create_session(CreateSessionRequest {
                user_id: user_id.parse().unwrap(),
                ip_address: get_client_ip(&req),
                user_agent: get_user_agent(&req),
                ..Default::default()
            })
            .await
        {
            Ok(s) => s.session_token,
            Err(e) => {
                log::error!("Failed to create session: {}", e);
                return HttpResponse::InternalServerError().json(AuthError {
                    error: "Failed to create session".to_string(),
                });
            }
        }
    };

    // Issue tokens bound to the session
    let mut claims =
        Claims::with_expiry_seconds(&user_id, "", true, crate::auth::token_ttl::access_secs()); // mfa_verified = true
    claims.sid = session_token.clone();

    let access_token = match encode_access_token(&claims, &state.jwt_private_key) {
        Ok(t) => t,
        Err(_) => {
            return HttpResponse::InternalServerError().json(AuthError {
                error: "Failed to generate token".to_string(),
            })
        }
    };

    let refresh_token = match encode_refresh_token(
        &claims,
        &state.jwt_private_key,
        crate::auth::token_ttl::refresh_secs(),
    ) {
        Ok(t) => t,
        Err(_) => {
            return HttpResponse::InternalServerError().json(AuthError {
                error: "Failed to generate refresh token".to_string(),
            })
        }
    };

    // 持久化 refresh token（与非 MFA 登录路径一致），
    // 否则 MFA 用户无法在 /auth/refresh 中校验、且登出时无法被 revoke-all 覆盖。
    use chrono::TimeDelta;
    let refresh_expires_at =
        Utc::now() + TimeDelta::seconds(crate::auth::token_ttl::refresh_secs());
    if let Ok(user_id_i64) = user_id.parse::<i64>() {
        if let Err(e) = store_refresh_token(
            pool.get_ref(),
            user_id_i64,
            &refresh_token,
            refresh_expires_at,
        )
        .await
        {
            log::error!("Failed to store MFA refresh token: {}", e);
        }
    } else {
        log::error!("Failed to parse MFA user_id '{}' as i64", user_id);
    }

    let response = HttpResponse::Ok().json(MfaLoginResponse {
        access_token: access_token.clone(),
        refresh_token: refresh_token.clone(),
        session_id: session_token,
    });

    let response = set_access_cookie(
        response,
        &access_token,
        crate::auth::token_ttl::access_secs(),
        cookie_scope(&req).as_deref(),
    );
    let response = set_refresh_cookie(
        response,
        &refresh_token,
        crate::auth::token_ttl::refresh_secs(),
        cookie_scope(&req).as_deref(),
    );
    attach_csrf_cookie(response, cookie_scope(&req).as_deref())
}

/// Logout - invalidate session and tokens
pub async fn logout(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    state: web::Data<AuthState>,
) -> HttpResponse {
    let scope = cookie_scope(&req);
    // Try to get session token from header or cookie
    let session_token = req
        .headers()
        .get("X-Session-Token")
        .and_then(|h| h.to_str().ok())
        .map(|s| s.to_string());

    // If we have a session token (from header), revoke it
    if let Some(ref token) = session_token {
        let session_manager = SessionManager::new(pool.get_ref().clone());
        if let Err(e) = session_manager.revoke_session(token, None, "logout").await {
            log::warn!("Failed to revoke session during logout: {}", e);
        }
    }

    // Fallback: extract session ID from access_token cookie
    if session_token.is_none() {
        if let Some(cookie) = req.cookie(&access_cookie_name(scope.as_deref())) {
            let access_token = cookie.value().to_string();
            if let Ok(claims) = decode_token_any(&access_token, &state.verification_keys()) {
                if !claims.sid.is_empty() {
                    let session_manager = SessionManager::new(pool.get_ref().clone());
                    if let Err(e) = session_manager
                        .revoke_session(&claims.sid, None, "logout")
                        .await
                    {
                        log::warn!("Failed to revoke session from access_token cookie: {}", e);
                    }
                }
            }
        }
    }

    // fix-sso-noauth-removal：Bearer-only 客户端（无 cookie/X-Session-Token）登出
    // 同样即时失效——解 Authorization access token 的 sid 撤销会话 + 全量吊销
    // 该用户 refresh tokens（登出后 token 不得存活至 TTL）
    //
    // 注（change implement-csrf-protection）：本处**不属** delta `auth`「访问令牌提取优先级 →
    // 单一实现」面——它不解令牌做**鉴权**，只在登出（CSRF 豁免面）里从 Bearer 取 `sid` 撤销会话；
    // cookie 形态的同类读取在上方以 `access_cookie_name(scope)` 单源命名完成。
    if session_token.is_none() {
        if let Some(bearer) = req
            .headers()
            .get("Authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            if let Ok(claims) = decode_token_any(&bearer, &state.verification_keys()) {
                if !claims.sid.is_empty() {
                    let session_manager = SessionManager::new(pool.get_ref().clone());
                    if let Err(e) = session_manager
                        .revoke_session(&claims.sid, None, "logout")
                        .await
                    {
                        log::warn!("Failed to revoke session from Bearer access_token: {}", e);
                    }
                }
                // 本分支只有 access token（无 refresh token 可吊销）：会话吊销已在上方完成，
                // refresh 硬门禁（claims.sid 会话活性校验）会拒绝其后续轮换 ⇒ 本机等价登出。
                // **不再** revoke_all_user_tokens：那会波及同账号其他设备（2026-09-22 用户裁决，
                // 见下方 cookie 分支说明）。日志按主体解析结果分支——非自然人主体 id 记 warn，
                // MUST NOT 打印 `user_id=0` 伪装成主体（登出的状态码与副作用不因本分支改变）。
                match common::context::natural_subject_id(&claims.sub) {
                    Some(user_id) => {
                        log::info!("Logout (Bearer): session revoked; user_id={user_id}")
                    }
                    None => log::warn!(
                        "Logout (Bearer): sub 非自然人主体 id，仅按 sid 吊销（不记 user_id）: {}",
                        claims.sub
                    ),
                }
            }
        }
    }

    // Also revoke refresh token from database
    if let Some(refresh_token) = req
        .cookie(&refresh_cookie_name(scope.as_deref()))
        .map(|c| c.value().to_string())
    {
        // **只吊销本次登录的这一条 refresh token**（2026-09-22 用户裁决）：
        // 原实现解出 user_id 后调 revoke_all_user_tokens ⇒ 一次登出令该账号**所有设备**的
        // refresh token 失效 ⇒ 其余设备 access token 存活到过期（≤15min）后续期失败 ⇒ 并发
        // 401（经 FE 放大为整树重挂载/闪回）。多机同账号是既定用法（登录不吊销其他会话，
        // 多会话并存），故登出语义应为「结束**本机**这次会话」。
        // 「登出全部设备」已由显式端点承担：DELETE /auth/sessions/all → revoke_other_sessions。
        // 会话吊销（上方 revoke_session）配合 refresh 的 claims.sid 活性硬门禁，已保证本机
        // 无法再续期；此处仅需让该 refresh token 立即失效（轮换路径同函数）。
        if let Ok(claims) = decode_token_any(&refresh_token, &state.verification_keys()) {
            if let Err(e) = revoke_refresh_token(pool.get_ref(), &refresh_token).await {
                log::warn!(
                    "Failed to revoke refresh token on logout (user_id={}): {}",
                    claims.sub,
                    e
                );
            }
        }
    }

    let response = clear_access_cookie(HttpResponse::Ok().finish(), scope.as_deref());
    let response = clear_refresh_cookie(response, scope.as_deref());
    clear_csrf_cookie(response, scope.as_deref())
}

/// Refresh access token using refresh token
pub async fn refresh(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    state: web::Data<AuthState>,
) -> HttpResponse {
    // Extract refresh token from cookie first, fall back to Authorization header
    //
    // 注（change implement-csrf-protection）：本处提取的是 **refresh token**（另一凭据），
    // 非 delta `auth`「访问令牌提取优先级」面；且 `/auth/refresh` 属 CSRF **豁免面**
    // （会话自举通道，见 SECURITY_SPEC §8.1）。
    let scope = cookie_scope(&req);
    let refresh_token = match req.cookie(&refresh_cookie_name(scope.as_deref())) {
        Some(c) => c.value().to_string(),
        None => {
            // Fallback: Bearer token in Authorization header (for SPAs / cross-origin clients)
            match req
                .headers()
                .get("Authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
            {
                Some(token) => token.to_string(),
                None => {
                    return HttpResponse::Unauthorized().json(AuthError {
                        error: "No refresh token".to_string(),
                    })
                }
            }
        }
    };

    // Validate refresh token against database (check: exists, not revoked, not expired)
    match is_valid_refresh_token(pool.get_ref(), &refresh_token).await {
        Ok(true) => {}
        Ok(false) => {
            log::warn!("Invalid or expired refresh token");
            return HttpResponse::Unauthorized().json(AuthError {
                error: "Invalid or expired refresh token".to_string(),
            });
        }
        Err(e) => {
            log::error!("Database error during refresh token validation: {}", e);
            return HttpResponse::InternalServerError().json(AuthError {
                error: "Token validation failed".to_string(),
            });
        }
    }

    // Decode and validate refresh token JWT
    let claims = match decode_token_any(&refresh_token, &state.verification_keys()) {
        Ok(c) => c,
        Err(e) => {
            log::warn!("Refresh token decode error: {}", e);
            return HttpResponse::Unauthorized().json(AuthError {
                error: "Invalid refresh token".to_string(),
            });
        }
    };

    // fix-approval-endpoint-gates：refresh 状态门禁（与 login 门禁同语义）——
    // disabled/pending_approval/pending 用户不得刷新 token（登录绕过漏洞）；
    // rejected 放行（维持「可登录重新申请」登录态）。
    // 主体解析 fail-closed（判定唯一实现 = common::context::natural_subject_id）：无法解析自然人
    // 主体 id（服务令牌 `client:*` / 畸形 sub）即拒绝刷新，MUST NOT 以主体 0 查状态门禁
    // （此前经 `_ =>` 分支亦为 401，但错误码 `ACCOUNT_INACTIVE` 把「主体非法」说成「账号停用」）。
    let Some(gate_user_id) = common::context::natural_subject_id(&claims.sub) else {
        log::warn!("Refresh rejected: sub 非自然人主体 id: {}", claims.sub);
        return HttpResponse::Unauthorized().json(AuthError {
            error: "INVALID_SUBJECT".to_string(),
        });
    };
    let gate_status: Option<String> =
        sqlx::query_scalar("SELECT status::text FROM isahl_auth.auth_users WHERE id = $1")
            .bind(gate_user_id)
            .fetch_optional(pool.get_ref())
            .await
            .unwrap_or(None);
    match gate_status.as_deref() {
        Some("active") | Some("rejected") => {}
        Some("pending_approval") => {
            return HttpResponse::Unauthorized().json(AuthError {
                error: "APPROVAL_PENDING".to_string(),
            });
        }
        _ => {
            return HttpResponse::Unauthorized().json(AuthError {
                error: "ACCOUNT_INACTIVE".to_string(),
            });
        }
    }

    // fix-sso-noauth-removal：refresh 会话活性门禁——refresh token 绑定的会话
    // 被吊销（管理端/登出）后不得继续轮换；sid 空 = 无会话旧载体（修复前签发的
    // OAuth/LDAP/MFA token），拒绝刷新强制重新登录（登出后无 TTL 残留）。
    if claims.sid.is_empty() {
        log::warn!("Refresh token without session binding (sid empty) rejected");
        return HttpResponse::Unauthorized().json(AuthError {
            error: "SESSION_NOT_BOUND".to_string(),
        });
    }
    if !crate::auth::session::is_session_active(pool.get_ref(), &claims.sid).await {
        log::warn!(
            "Refresh rejected: SSO session '{}' is revoked/expired",
            claims.sid
        );
        return HttpResponse::Unauthorized().json(AuthError {
            error: "SESSION_REVOKED".to_string(),
        });
    }

    // Revoke old refresh token (rotation)
    if let Err(e) = revoke_refresh_token(pool.get_ref(), &refresh_token).await {
        log::error!("Failed to revoke old refresh token: {}", e);
    }

    // Issue new access token using refresh_access_token helper
    let (new_access_token, _new_claims) = match jwt::refresh_access_token(
        &claims,
        &state.jwt_private_key,
        crate::auth::token_ttl::access_secs(),
    ) {
        Ok(result) => result,
        Err(e) => {
            log::error!("Failed to refresh access token: {}", e);
            return HttpResponse::InternalServerError().json(AuthError {
                error: "Failed to generate token".to_string(),
            });
        }
    };

    // Issue new refresh token (rotation)
    let new_refresh_token = match encode_refresh_token(
        &claims,
        &state.jwt_private_key,
        crate::auth::token_ttl::refresh_secs(),
    ) {
        Ok(t) => t,
        Err(_) => {
            return HttpResponse::InternalServerError().json(AuthError {
                error: "Failed to generate refresh token".to_string(),
            })
        }
    };

    // Store new refresh token in database
    use chrono::TimeDelta;
    let expires_at = Utc::now() + TimeDelta::seconds(crate::auth::token_ttl::refresh_secs());
    // 复用门禁已解析的主体 id（`None` 已在上方 401）——MUST NOT 重新解析或降级为主体 0。
    let user_id_i64 = gate_user_id;
    if let Err(e) =
        store_refresh_token(pool.get_ref(), user_id_i64, &new_refresh_token, expires_at).await
    {
        log::error!("Failed to store new refresh token: {}", e);
    }
    let response = HttpResponse::Ok().json(RefreshResponse {
        access_token: new_access_token.clone(),
        refresh_token: new_refresh_token.clone(),
        token_type: "Bearer".to_string(),
        expires_in: crate::auth::token_ttl::access_secs().max(0) as u64,
    });

    let response = set_access_cookie(
        response,
        &new_access_token,
        crate::auth::token_ttl::access_secs(),
        scope.as_deref(),
    );
    let response = set_refresh_cookie(
        response,
        &new_refresh_token,
        crate::auth::token_ttl::refresh_secs(),
        scope.as_deref(),
    );
    // refresh 成功重签发 CSRF（design.md §6 轮换；亦是 csrf 丢失后的恢复通道 §7）
    attach_csrf_cookie(response, scope.as_deref())
}

/// Current user info (GET /auth/me)
///
/// Returns the authenticated user's profile data.
/// Requires valid JWT access_token in Cookie or Authorization header.
pub async fn me(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    state: web::Data<AuthState>,
) -> HttpResponse {
    // 令牌提取走共享实现（scoped cookie → Bearer → 环境 cookie）——避免各处理器
    // 自行「cookie 优先」导致跨应用身份串号（fix-auth-token-precedence）
    let access_token = match jwt::extract_token(&req) {
        Some(t) => t,
        None => {
            return HttpResponse::Unauthorized().json(AuthError {
                error: "No authentication token".to_string(),
            })
        }
    };

    // Decode and validate JWT
    let claims = match decode_token_any(&access_token, &state.verification_keys()) {
        Ok(c) => c,
        Err(e) => {
            log::warn!("Access token decode error in /auth/me: {}", e);
            return HttpResponse::Unauthorized().json(AuthError {
                error: "Invalid or expired token".to_string(),
            });
        }
    };

    // Parse user ID from claims
    let user_id: i64 = match claims.sub.parse() {
        Ok(id) => id,
        Err(_) => {
            return HttpResponse::Unauthorized().json(AuthError {
                error: "Invalid user ID in token".to_string(),
            })
        }
    };

    // Look up user from database with NGAC attributes and accessible modules
    let user_row = sqlx::query_as::<
        _,
        (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            bool,
            String,
            Vec<String>,
            Vec<String>,
        ),
    >(
        r#"
        SELECT
            u.id::TEXT,
            u.username,
            (SELECT e.email FROM isahl_auth.auth_user_emails e
              WHERE e.fk_user = u.id AND e.deleted_at IS NULL
              ORDER BY e.is_primary DESC, e.id LIMIT 1) AS email,
            COALESCE(u.display_name, u.username) AS name,
            u.display_name,
            u.user_type::text,
            u.is_active,
            u.status::text,
            COALESCE(
                array_agg(DISTINCT ua.o_name) FILTER (WHERE ua.o_name IS NOT NULL),
                '{}'::TEXT[]
            ) AS ngac_user_attributes,
            COALESCE(
                array_agg(DISTINCT oa.resource_identifier) FILTER (
                    WHERE oa.resource_type = 'module' AND oa.resource_identifier IS NOT NULL
                ),
                '{}'::TEXT[]
            ) AS accessible_modules
        FROM isahl_auth.auth_users u
        -- 有效 UA 集 = 判定链 PIP 单源（直派 ∪ 认知派生 ∪ 委托派生 ∪ 祖先闭包 + 时效）
        LEFT JOIN isahl_auth.effective_ua_ids(u.id) eu ON TRUE
        LEFT JOIN isahl_auth.ngac_user_attribute ua
            ON ua.id = eu.ua_id
        LEFT JOIN isahl_auth.ngac_association assoc
            ON assoc.fk_user_attribute = ua.id
        LEFT JOIN isahl_auth.ngac_object_attribute oa
            ON oa.id = assoc.fk_object_attribute
        WHERE u.id = $1 AND u.is_active = true
        GROUP BY u.id, u.username, u.display_name, u.user_type, u.is_active, u.status
        "#,
    )
    .bind(user_id)
    .fetch_optional(pool.get_ref())
    .await;

    match user_row {
        Ok(Some((
            id,
            username,
            email,
            name,
            display_name,
            user_type,
            is_active,
            status,
            ngac_attrs,
            modules,
        ))) => {
            // 门户归属（NGAC 属性驱动，唯一推导源 = auth::portal::derive_portal_scope；
            // GATEWAY_DESIGN_SPEC §3.3）——扁平业务角色名不参与门户判定
            let portal_scope: Vec<String> = crate::auth::portal::derive_portal_scope(&ngac_attrs);
            let portal_default = if portal_scope.len() == 1 && portal_scope[0] == "storefront" {
                "storefront"
            } else {
                "workbench"
            };

            // ── NGAC 逐资源权限矩阵（与 PDP 同一关联集；条件按 NGAC_SPEC §2.4 fail-closed 求值）──
            // 供 Gateway 前端 usePermission/PermissionGate 做 UI 显隐判定；服务端 PEP/PDP 仍为准。
            // v2 条件上下文（add-ngac-condition-v2）：用户有效 UA 名 = ngac_attrs（直接指派）
            // ∪ 认知/委托派生名；OA 闭包名与 rhai 求值器**逐行**构造（tasks 1.3，见下）
            // 扩展表运行时幂等自愈（零 DDL 交付，add-ngac-runtime-ensure）——
            // 派生名查询引用 ngac_delegation（DELEGATED_CTE），MUST 先行
            crate::ngac::ensure::ensure_ngac_extension_tables(pool.get_ref()).await;
            // 有效 UA 集 = 判定链 PIP 单源（`isahl_auth.effective_ua_ids`）：直派 ∪ 认知派生
            // ∪ 委托派生 ∪ 祖先闭包 + 时效。此前本处自持同构 SQL（与 PIP 同 CTE 的双份实现）。
            let derived_ua_names: Vec<String> = {
                let names: Vec<String> = sqlx::query_scalar(
                    "SELECT ua.o_name FROM isahl_auth.ngac_user_attribute ua \
                     JOIN isahl_auth.effective_ua_ids($1) eu ON eu.ua_id = ua.id \
                     WHERE ua.deleted_at IS NULL",
                )
                .bind(user_id)
                .fetch_all(pool.get_ref())
                .await
                .unwrap_or_default();
                names
            };
            let mut user_ua_names: Vec<String> = ngac_attrs.clone();
            for n in derived_ua_names {
                if !user_ua_names.contains(&n) {
                    user_ua_names.push(n);
                }
            }
            // 逐行求值上下文的 OA 元数据（tasks 1.3）：闭包名与 `resource` 按**行内 OA** 精确构造。
            // 原实现以「集合级 OA 名全集」充当每行 `oa_closure_names` ⇒ v2 `object_attr_in` 过匹配
            // （任意集合 OA 同名即满足 = 放行方向），与 §2.4 v2「同源 OA 闭包名」要求不符。
            // 元数据全表读取（OA 表小；本面每会话一次，非每请求）；闭包唯一实现 = `pdp::ancestor_closure`。
            let oa_meta: Vec<(i64, String, Vec<i64>, String, i64)> = sqlx::query_as(
                "SELECT id, o_name, COALESCE(ancestor_ids, '{}'::bigint[]), \
                        COALESCE(resource_type, ''), COALESCE(fk_resource, 0) \
                   FROM isahl_auth.ngac_object_attribute WHERE deleted_at IS NULL",
            )
            .fetch_all(pool.get_ref())
            .await
            .unwrap_or_default();
            let oa_anc: std::collections::HashMap<i64, Vec<i64>> = oa_meta
                .iter()
                .map(|(id, _, anc, _, _)| (*id, anc.clone()))
                .collect();
            let oa_names: std::collections::HashMap<i64, String> = oa_meta
                .iter()
                .map(|(id, name, _, _, _)| (*id, name.clone()))
                .collect();
            // 认知派生 UA 先物化（幂等，warn 降级），再并入有效 UA 集
            // （add-ngac-cognition-derived-ua D3）
            common::ngac_org::ensure_cognition_uas(pool.get_ref(), user_id).await;
            // 权限矩阵的有效 UA 集 = 判定链 PIP 单源（含直派 ∪ 认知派生 ∪ 委托派生 ∪ 祖先闭包 + 时效）
            let perm_sql = r#"
                SELECT oa.resource_type, oa.id, COALESCE(oa.fk_resource, 0), ar.o_name, assoc.conditions
                FROM isahl_auth.effective_ua_ids($1) eu
                JOIN isahl_auth.ngac_user_attribute ua ON ua.id = eu.ua_id
                JOIN isahl_auth.ngac_association assoc ON assoc.fk_user_attribute = ua.id
                JOIN isahl_auth.ngac_object_attribute oa ON oa.id = assoc.fk_object_attribute
                JOIN isahl_auth.ngac_access_right ar ON ar.id = ANY(assoc.ak_access_rights)
                WHERE ua.deleted_at IS NULL
                  AND assoc.deleted_at IS NULL
                  AND oa.deleted_at IS NULL
                "#;
            // 判定链 PIP 单源 SQL（字面，无插值）
            let perm_rows = sqlx::query_as::<
                _,
                (String, i64, i64, String, Option<serde_json::Value>),
            >(perm_sql)
            .bind(user_id)
            .fetch_all(pool.get_ref())
            .await;

            let mut perm_map: std::collections::HashMap<
                String,
                std::collections::BTreeSet<String>,
            > = std::collections::HashMap::new();
            match perm_rows {
                Ok(rows) => {
                    for (resource_type, oa_id, fk_resource, action, conditions) in rows {
                        // 逐行上下文（tasks 1.3）：本行 OA 闭包名 + `"{resource_type}:{fk_resource}"`
                        // （与 PEP/decide 同源）+ 真实 `user_id` ⇒ rhai 与 v2 求值和真决策同语义。
                        let ctx = ConditionContext {
                            now: Utc::now(),
                            user_ua_names: user_ua_names.clone(),
                            oa_closure_names: ancestor_closure(oa_id, &oa_anc)
                                .iter()
                                .filter_map(|id| oa_names.get(id).cloned())
                                .collect(),
                            rhai_eval: Some(ngac_host::rhai_condition_evaluator(
                                user_id,
                                format!("{resource_type}:{fk_resource}"),
                                action.clone(),
                            )),
                        };
                        if !evaluate_conditions(&conditions, &ctx) {
                            // 条件不满足（含非法字段/未知键，失败封闭）→ 该条关联不授予
                            continue;
                        }
                        perm_map.entry(resource_type).or_default().insert(action);
                    }
                }
                Err(e) => {
                    // 权限矩阵失败不阻断 me：降级为空矩阵（安全侧收紧），仅告警
                    log::warn!(
                        "Failed to resolve NGAC permissions for user {}: {}",
                        user_id,
                        e
                    );
                }
            }
            // prohibition 扣减（deny-overrides 对齐，fix-ngac-decision-consistency D6）：
            // 用户有效 UA 集命中的 active prohibition（conditions 同一 fail-closed 求值）
            // 对应 (resource_type, action) 从矩阵剔除——UI 显隐与服务端裁决一致。
            // 有效 UA 集 = 判定链 PIP 单源
            let denial_sql = r#"
                SELECT oa.resource_type, oa.id, COALESCE(oa.fk_resource, 0), ar.o_name, p.conditions
                FROM isahl_auth.effective_ua_ids($1) eu
                JOIN isahl_auth.ngac_prohibition p ON p.fk_user_attribute = eu.ua_id
                JOIN isahl_auth.ngac_object_attribute oa ON oa.id = p.fk_object_attribute
                JOIN isahl_auth.ngac_access_right ar ON ar.id = ANY(p.ak_access_rights)
                WHERE p.is_active AND p.deleted_at IS NULL AND oa.deleted_at IS NULL
                "#;
            match sqlx::query_as::<_, (String, i64, i64, String, Option<serde_json::Value>)>(
                denial_sql,
            )
            .bind(user_id)
            .fetch_all(pool.get_ref())
            .await
            {
                Ok(rows) => {
                    for (resource_type, oa_id, fk_resource, action, conditions) in rows {
                        // 逐行上下文（同 perm 侧）：prohibition 条件与真决策同语义
                        let ctx = ConditionContext {
                            now: Utc::now(),
                            user_ua_names: user_ua_names.clone(),
                            oa_closure_names: ancestor_closure(oa_id, &oa_anc)
                                .iter()
                                .filter_map(|id| oa_names.get(id).cloned())
                                .collect(),
                            rhai_eval: Some(ngac_host::rhai_condition_evaluator(
                                user_id,
                                format!("{resource_type}:{fk_resource}"),
                                action.clone(),
                            )),
                        };
                        if !evaluate_conditions(&conditions, &ctx) {
                            // 条件不满足（失败封闭）→ 该条 prohibition 不生效，不扣减
                            continue;
                        }
                        if let Some(actions) = perm_map.get_mut(&resource_type) {
                            actions.remove(&action);
                        }
                    }
                }
                Err(e) => {
                    log::warn!(
                        "Failed to resolve NGAC prohibition subtraction for user {}: {}",
                        user_id,
                        e
                    );
                }
            }
            let permissions: serde_json::Map<String, serde_json::Value> = perm_map
                .iter()
                .map(|(rt, actions)| {
                    let list: Vec<&str> = actions.iter().map(|a| a.as_str()).collect();
                    (rt.clone(), serde_json::json!(list))
                })
                .collect();

            // ── 岗位解析（isahl 登录可查自身所在岗位）──
            // 链：auth_users.id → (zc_id_empl-agent / zc_id_empl-natural 的 fk_user)
            //      → zc_id_subj-post_rr_employee(ref_right=雇员) → zc_id_subj-position(ref_left=岗位)
            // 与 Framework/backend/contacts 岗位解析链同构；失败降级为空数组 + 告警（不阻断 me）。
            let position_rows: Vec<(i64, String, Option<String>)> =
                match sqlx::query_as::<_, (i64, String, Option<String>)>(
                    r#"
                SELECT sp.id, sp.code, sp.notice
                FROM isahl."zc_id_empl-agent" ea
                JOIN isahl."zc_id_subj-post_rr_employee" spre
                    ON spre.ref_right = ea.id AND spre.deleted_at IS NULL
                JOIN isahl."zc_id_subj-position" sp
                    ON sp.id = spre.ref_left AND sp.deleted_at IS NULL
                WHERE ea.fk_user = $1 AND ea.deleted_at IS NULL
                UNION
                SELECT sp.id, sp.code, sp.notice
                FROM isahl."zc_id_empl-natural" en
                JOIN isahl."zc_id_subj-post_rr_employee" spre
                    ON spre.ref_right = en.id AND spre.deleted_at IS NULL
                JOIN isahl."zc_id_subj-position" sp
                    ON sp.id = spre.ref_left AND sp.deleted_at IS NULL
                WHERE en.fk_user = $1 AND en.deleted_at IS NULL
                "#,
                )
                .bind(user_id)
                .fetch_all(pool.get_ref())
                .await
                {
                    Ok(rows) => rows,
                    Err(e) => {
                        log::warn!("Failed to resolve positions for user {}: {}", user_id, e);
                        Vec::new()
                    }
                };
            let positions: Vec<serde_json::Value> = position_rows
                .iter()
                .map(|(id, code, notice)| {
                    serde_json::json!({
                        "id": id.to_string(),
                        "code": code,
                        "name": notice.clone().unwrap_or_default(),
                    })
                })
                .collect();

            // ── 主体认知（refactor-subject-perspective-chain）──
            // auth_users.entity_table/entity_id → zc_id_subjects 继承链父表统一解析
            // （empl-natural / orga-non-banking-legal 等全部可绑定实体均为 subjects 后代，
            // 父表查询继承链统一可见，无需按 entity_table 分派）。
            // 未绑定/悬空/失败 → null + 告警（不阻断 me）。
            let subject: serde_json::Value =
                match sqlx::query_as::<_, (Option<String>, Option<i64>)>(
                    "SELECT entity_table, entity_id FROM isahl_auth.auth_users WHERE id = $1",
                )
                .bind(user_id)
                .fetch_optional(pool.get_ref())
                .await
                {
                    Ok(Some((Some(table), Some(entity_id)))) if entity_id > 0 => {
                        match sqlx::query_as::<_, (Option<String>, Option<String>)>(
                            "SELECT code, notice FROM isahl.zc_id_subjects \
                         WHERE id = $1 AND deleted_at IS NULL",
                        )
                        .bind(entity_id)
                        .fetch_optional(pool.get_ref())
                        .await
                        {
                            Ok(Some((code, notice))) => serde_json::json!({
                                // zuid 量级超 JS 安全整数——字符串化（对齐 common::serde_zuid 约定）
                                "id": entity_id.to_string(),
                                "code": code.unwrap_or_default(),
                                "name": notice.unwrap_or_default(),
                                "entity_table": table,
                            }),
                            Ok(None) => {
                                log::warn!(
                                    "User {} 主体绑定悬空: entity_table={} entity_id={}",
                                    user_id,
                                    table,
                                    entity_id
                                );
                                serde_json::Value::Null
                            }
                            Err(e) => {
                                log::warn!("Failed to resolve subject for user {}: {}", user_id, e);
                                serde_json::Value::Null
                            }
                        }
                    }
                    Ok(_) => serde_json::Value::Null,
                    Err(e) => {
                        log::warn!("Failed to read entity binding for user {}: {}", user_id, e);
                        serde_json::Value::Null
                    }
                };

            // ── 视角解析（主体→岗位→视角关联行→视角标签链的「我」侧）──
            // 视角标签宿主 = 岗位↔主体关联行（relation-post_view_r_tags: ref_left=关联行, ref_right=标签）：
            // 我的视角 = 我的岗位集合各自名下关联行的标签集合。失败降级为空数组 + 告警（不阻断 me）。
            let perspectives: Vec<serde_json::Value> = if position_rows.is_empty() {
                Vec::new()
            } else {
                let position_ids: Vec<i64> = position_rows.iter().map(|(id, _, _)| *id).collect();
                match sqlx::query_as::<_, (i64, String, Option<String>)>(
                    r#"SELECT v.ref_left, vt.code, vt.notice
                       FROM isahl."zc_id_subj-post_rr_view" v
                       JOIN isahl."zc_id_relation-post_view_r_tags" r
                           ON r.ref_left = v.id AND r.deleted_at IS NULL
                       JOIN isahl."zc_id_tags-post_view" vt
                           ON vt.id = r.ref_right AND vt.deleted_at IS NULL
                       WHERE v.deleted_at IS NULL AND v.ref_left = ANY($1)
                       GROUP BY v.ref_left, vt.code, vt.notice, vt.o_number, vt.id
                       ORDER BY v.ref_left, vt.o_number, vt.id"#,
                )
                .bind(&position_ids)
                .fetch_all(pool.get_ref())
                .await
                {
                    Ok(tag_rows) => position_rows
                        .iter()
                        .map(|(pid, pcode, pnotice)| {
                            let view_tags: Vec<serde_json::Value> = tag_rows
                                .iter()
                                .filter(|(ref_left, _, _)| ref_left == pid)
                                .map(|(_, tcode, tnotice)| {
                                    serde_json::json!({
                                        "code": tcode,
                                        "name": tnotice.clone().unwrap_or_default(),
                                    })
                                })
                                .collect();
                            serde_json::json!({
                                "position_id": pid.to_string(),
                                "position_code": pcode,
                                "position_name": pnotice.clone().unwrap_or_default(),
                                "view_tags": view_tags,
                            })
                        })
                        .collect(),
                    Err(e) => {
                        log::warn!("Failed to resolve perspectives for user {}: {}", user_id, e);
                        Vec::new()
                    }
                }
            };

            // ── 邮箱列表（1:N，auth_user_emails；email 为可选认证链路，非唯一基点）──
            let emails: Vec<serde_json::Value> =
                match sqlx::query_as::<_, (String, bool)>(
                    "SELECT email, is_primary FROM isahl_auth.auth_user_emails \
                     WHERE fk_user = $1 AND deleted_at IS NULL ORDER BY is_primary DESC, id ASC",
                )
                .bind(user_id)
                .fetch_all(pool.get_ref())
                .await
                {
                    Ok(rows) => rows
                        .into_iter()
                        .map(|(email, is_primary)| {
                            serde_json::json!({ "email": email, "is_primary": is_primary })
                        })
                        .collect(),
                    Err(e) => {
                        log::warn!("Failed to resolve emails for user {}: {}", user_id, e);
                        Vec::new()
                    }
                };

            HttpResponse::Ok().json(serde_json::json!({
                "user": {
                    "id": id.to_string(),
                    "username": username,
                    "user_type": user_type,
                    "email": email,
                    "name": name.unwrap_or_default(),
                    "display_name": display_name.or(username.clone()),
                    "is_active": is_active,
                    "status": status,
                    "ngac_user_attributes": ngac_attrs,
                    "attributes": {
                        "portal-scope": portal_scope,
                        "portal-default": portal_default,
                    },
                    "accessible_modules": modules,
                    "permissions": permissions,
                    "positions": positions,
                    "subject": subject,
                    "perspectives": perspectives,
                    "emails": emails,
                }
            }))
        }
        Ok(None) => HttpResponse::NotFound().json(AuthError {
            error: "User not found".to_string(),
        }),
        Err(e) => {
            log::error!("Database error in /auth/me: {}", e);
            HttpResponse::InternalServerError().json(AuthError {
                error: "Internal server error".to_string(),
            })
        }
    }
}

/// Configure auth routes
pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.route("/login", web::post().to(login))
        .route("/login/mfa", web::post().to(login_mfa))
        // 邮箱验证码登录（add-password-reset-and-auth-fixes D3；purpose='login' 内联核验）
        .route("/login/email-code", web::post().to(login_email_code))
        .route("/login/ldap", web::post().to(crate::auth::ldap::ldap_login))
        // 微信小程序一键登录（wechat-miniapp-one-tap-login；fromType 区分小程序来源）
        .route(
            "/wechat/miniapp/login",
            web::post().to(crate::auth::wechat_miniapp::miniapp_login),
        )
        .route("/register", web::post().to(crate::auth::register::register))
        // 外部主体注册通道（add-dual-register-channels）：OpenActivity 门户专用
        .route(
            "/register/external",
            web::post().to(crate::auth::register::register_external),
        )
        .route("/me", web::get().to(me))
        .route(
            "/ldap/configs",
            web::get().to(crate::auth::ldap::list_ldap_configs),
        )
        .route(
            "/ldap/test",
            web::post().to(crate::auth::ldap::test_ldap_connection),
        )
        .route("/logout", web::post().to(logout))
        .route("/refresh", web::post().to(refresh))
        .route("/sessions", web::get().to(list_sessions))
        // 注意：/sessions/all 必须先于 /sessions/{token} 注册，否则 "all" 被 {token} 捕获
        .route("/sessions/all", web::delete().to(revoke_other_sessions))
        .route("/sessions/{token}", web::delete().to(revoke_session))
        .route(
            "/portal-context",
            web::get().to(crate::auth::portal::get_portal_context),
        )
        .route(
            "/check-access",
            web::post().to(crate::auth::check_access::check_access),
        )
        .configure(crate::auth::email::configure_routes)
        .configure(crate::auth::sms::configure_routes);
}
