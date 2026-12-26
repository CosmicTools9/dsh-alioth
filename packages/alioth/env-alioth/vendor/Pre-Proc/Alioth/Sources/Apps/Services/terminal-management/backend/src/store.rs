//! 终端台账仓储：读 `isahl.zc_id_device`（继承含叶表），注册写
//! `isahl."zc_id_devi-chess"` + 同步 `isahl_auth.auth_users`（同一事务）。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::types::Json;
use sqlx::{PgPool, Postgres, Transaction};

/// 席位终端类型（对外契约）。
pub const SCREEN_TYPES: [&str; 3] = ["cockpit", "vehicle-commander", "soldier"];

/// 设备台账的注册三元坐标（与 R-Chess `DEVICE_COORDS` 同源）。
const DEVICE_COORDS: (&str, &str, &str) = ("TX", "FJA", "↓_GG");

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTerminalRequest {
    pub code: String,
    pub username: String,
    /// New terminal accounts require a password; linking an existing SSO account
    /// ignores it (the SSO password is never overwritten by registration).
    pub password: Option<String>,
    pub display_name: Option<String>,
    pub fk_user: Option<String>,
    pub screen_type: Option<String>,
    pub scenario_id: Option<String>,
    pub surface: Option<String>,
    pub invalid_at: Option<String>,
    pub token: Option<String>,
    pub device_id: Option<String>,
    pub profile: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateTerminalRequest {
    pub code: Option<String>,
    pub display_name: Option<String>,
    pub fk_user: Option<String>,
    pub screen_type: Option<String>,
    pub scenario_id: Option<String>,
    pub surface: Option<String>,
    pub invalid_at: Option<String>,
    pub device_id: Option<String>,
    pub notice: Option<String>,
    pub profile: Option<Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResult {
    pub id: String,
    pub deleted_at: String,
    pub deleted_by: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQuery {
    pub screen_type: Option<String>,
    pub scenario_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalListResponse {
    pub items: Vec<TerminalRow>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalResponse {
    pub data: TerminalRow,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalDeleteResponse {
    pub data: DeleteResult,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalRow {
    pub id: String,
    pub code: String,
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub screen_type: Option<String>,
    pub scenario_id: Option<String>,
    pub surface: Option<String>,
    pub invalid_at: Option<String>,
    pub device_id: Option<String>,
    pub has_password: bool,
    pub has_token: bool,
    pub profile: Value,
    pub created_by_id: Option<String>,
    pub updated_by_id: Option<String>,
    pub updated_at: Option<String>,
    /// 实时席位字段（v-command-link 内存态合并；无实时记录时 offline/degraded）。
    pub online: bool,
    pub status: String,
    pub last_seen: Option<String>,
    pub live_client_id: Option<String>,
}

/// 注册终端：校验 → 哈希 → 事务内写叶表 + auth_users；任一步失败回滚。
pub async fn register_terminal(
    pool: &PgPool,
    request: &CreateTerminalRequest,
    actor_id: i64,
) -> Result<TerminalRow, String> {
    let code = request.code.trim();
    let username = request.username.trim();
    if code.is_empty() {
        return Err("code 不能为空".to_string());
    }
    if username.is_empty() {
        return Err("username 不能为空".to_string());
    }

    let mut profile = match request.profile.clone() {
        Some(Value::Object(object)) => Value::Object(object),
        _ => json!({}),
    };
    let screen_type = request.screen_type.clone().or_else(|| {
        profile
            .get("screenType")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    if let Some(screen_type) = &screen_type {
        if !SCREEN_TYPES.contains(&screen_type.as_str()) {
            return Err(format!(
                "screenType 非法：{screen_type}（允许 {}）",
                SCREEN_TYPES.join(", ")
            ));
        }
        profile["screenType"] = json!(screen_type);
    }
    if let Some(scenario_id) = &request.scenario_id {
        profile["scenarioId"] = json!(scenario_id);
    }
    if let Some(surface) = &request.surface {
        profile["surface"] = json!(surface);
    }
    if let Some(display_name) = &request.display_name {
        profile["displayName"] = json!(display_name);
    }

    let fk_user = parse_optional_id(request.fk_user.as_deref(), "fkUser")?;
    let device_id = parse_optional_id(request.device_id.as_deref(), "deviceId")?;
    let invalid_at = match request.invalid_at.as_deref() {
        Some(value) if !value.trim().is_empty() => Some(
            DateTime::parse_from_rfc3339(value)
                .map_err(|_| "invalidAt 必须是 RFC3339 时间".to_string())?
                .with_timezone(&Utc),
        ),
        _ => None,
    };
    let token = request.token.as_deref().filter(|value| !value.is_empty());

    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("begin tx: {error}"))?;

    let existing_auth = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM isahl_auth.auth_users WHERE username = $1 LIMIT 1",
    )
    .bind(username)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| format!("find auth user: {error}"))?;
    let existing_terminal = sqlx::query_scalar::<_, i64>(
        r#"SELECT id FROM isahl."zc_id_devi-chess"
           WHERE username = $1 AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(username)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| format!("find terminal: {error}"))?;

    // 终端编码在活动行内唯一：同账号重注册是改行而非新行，查重须排除其既有终端自身。
    ensure_code_available(&mut tx, code, existing_terminal.unwrap_or(0)).await?;

    // 已存在的 SSO 账号只允许“链接”为终端，不在注册链路里重置 SSO 密码；
    // 新终端账号才创建 auth_users 并写入 argon2id。
    let auth_id = match existing_auth {
        Some(auth_id) => auth_id,
        None => {
            let password = request
                .password
                .as_deref()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "新终端账号必须提供 password".to_string())?;
            let password_hash = hash_password(password.to_string()).await?;
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO isahl_auth.auth_users \
                 (username, password_hash, display_name, created_by_id, created_at, updated_at) \
                 VALUES ($1, $2, $3, $4, NOW(), NOW()) RETURNING id",
            )
            .bind(username)
            .bind(&password_hash)
            .bind(&request.display_name)
            .bind(actor_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| format!("insert auth user: {error}"))?
        }
    };

    let coords = resolve_device_coords(&mut tx).await?;
    let profile_json = Json(profile.clone());

    let terminal_id = match existing_terminal {
        Some(terminal_id) => {
            sqlx::query(
                r#"UPDATE isahl."zc_id_devi-chess" SET
                     code = $2, fk_user = $3, dk_scene = $4, dk_factor = $5, dk_function = $6,
                     username = $7, token = $8, password_id = $9, invalid_at = $10,
                     profile = $11, device_id = $12, updated_at = NOW(), updated_by_id = $13
                   WHERE id = $1"#,
            )
            .bind(terminal_id)
            .bind(code)
            .bind(fk_user)
            .bind(coords.0)
            .bind(coords.1)
            .bind(coords.2)
            .bind(username)
            .bind(token)
            .bind(auth_id)
            .bind(invalid_at)
            .bind(&profile_json)
            .bind(device_id)
            .bind(actor_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| format!("update terminal leaf: {error}"))?;
            terminal_id
        }
        None => sqlx::query_scalar::<_, i64>(
            r#"INSERT INTO isahl."zc_id_devi-chess"
                 (code, fk_user, dk_scene, dk_factor, dk_function, username, token,
                  password_id, invalid_at, profile, device_id, created_by_id, updated_by_id,
                  created_at, updated_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $12, NOW(), NOW())
               RETURNING id"#,
        )
        .bind(code)
        .bind(fk_user)
        .bind(coords.0)
        .bind(coords.1)
        .bind(coords.2)
        .bind(username)
        .bind(token)
        .bind(auth_id)
        .bind(invalid_at)
        .bind(&profile_json)
        .bind(device_id)
        .bind(actor_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| format!("insert terminal leaf: {error}"))?,
    };

    tx.commit()
        .await
        .map_err(|error| format!("commit terminal registration: {error}"))?;

    get_terminal(pool, &terminal_id.to_string())
        .await?
        .ok_or_else(|| "registered terminal not found after commit".to_string())
}

pub async fn list_terminals(pool: &PgPool, query: &ListQuery) -> Result<Vec<TerminalRow>, String> {
    if let Some(screen_type) = &query.screen_type {
        if !SCREEN_TYPES.contains(&screen_type.as_str()) {
            return Err(format!("screenType 非法：{screen_type}"));
        }
    }
    let rows = sqlx::query(
        r#"SELECT d.id, d.code, l.username,
                  COALESCE(u.display_name, l.profile->>'displayName') AS display_name,
                  l.invalid_at, l.device_id,
                  (l.password_id IS NOT NULL OR l.password IS NOT NULL) AS has_password,
                  (l.token IS NOT NULL) AS has_token,
                  l.profile,
                  d.created_by_id, d.updated_by_id, d.updated_at
             FROM isahl.zc_id_device d
             LEFT JOIN isahl."zc_id_devi-chess" l ON l.id = d.id
             LEFT JOIN isahl_auth.auth_users u ON u.id = l.password_id
            WHERE d.deleted_at IS NULL
              AND ($1::text IS NULL OR l.profile->>'screenType' = $1)
              AND ($2::text IS NULL OR l.profile->>'scenarioId' = $2)
            ORDER BY d.created_at DESC
            LIMIT 500"#,
    )
    .bind(query.screen_type.as_deref())
    .bind(query.scenario_id.as_deref())
    .fetch_all(pool)
    .await
    .map_err(|error| format!("list terminals: {error}"))?;
    let mut terminals = rows
        .iter()
        .map(row_to_terminal)
        .collect::<Result<Vec<_>, _>>()?;
    crate::live::enrich_terminals(&mut terminals).await;
    Ok(terminals)
}

pub async fn get_terminal(pool: &PgPool, id: &str) -> Result<Option<TerminalRow>, String> {
    let id = id
        .parse::<i64>()
        .map_err(|_| format!("terminal id 非法：{id}"))?;
    let row = sqlx::query(
        r#"SELECT d.id, d.code, l.username,
                  COALESCE(u.display_name, l.profile->>'displayName') AS display_name,
                  l.invalid_at, l.device_id,
                  (l.password_id IS NOT NULL OR l.password IS NOT NULL) AS has_password,
                  (l.token IS NOT NULL) AS has_token,
                  l.profile,
                  d.created_by_id, d.updated_by_id, d.updated_at
             FROM isahl.zc_id_device d
             LEFT JOIN isahl."zc_id_devi-chess" l ON l.id = d.id
             LEFT JOIN isahl_auth.auth_users u ON u.id = l.password_id
            WHERE d.id = $1 AND d.deleted_at IS NULL"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("get terminal: {error}"))?;
    let mut terminal = row.as_ref().map(row_to_terminal).transpose()?;
    if let Some(terminal) = terminal.as_mut() {
        crate::live::enrich_terminals(std::slice::from_mut(terminal)).await;
    }
    Ok(terminal)
}

pub async fn update_terminal(
    pool: &PgPool,
    id: &str,
    request: &UpdateTerminalRequest,
    actor_id: i64,
) -> Result<Option<TerminalRow>, String> {
    let id = id
        .parse::<i64>()
        .map_err(|_| format!("terminal id 非法：{id}"))?;
    let code = match request.code.as_deref() {
        Some(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
        Some(_) => return Err("code 不能为空".to_string()),
        None => None,
    };
    let fk_user_provided = request.fk_user.is_some();
    let fk_user = parse_optional_id(request.fk_user.as_deref(), "fkUser")?;
    let device_id_provided = request.device_id.is_some();
    let device_id = parse_optional_id(request.device_id.as_deref(), "deviceId")?;
    let invalid_at_provided = request.invalid_at.is_some();
    let invalid_at = match request.invalid_at.as_deref() {
        Some(value) if !value.trim().is_empty() => Some(
            DateTime::parse_from_rfc3339(value)
                .map_err(|_| "invalidAt 必须是 RFC3339 时间".to_string())?
                .with_timezone(&Utc),
        ),
        _ => None,
    };

    let mut profile_patch = match &request.profile {
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err("profile 必须是对象".to_string()),
        None => serde_json::Map::new(),
    };
    if let Some(screen_type) = request.screen_type.as_deref() {
        if !SCREEN_TYPES.contains(&screen_type) {
            return Err(format!(
                "screenType 非法：{screen_type}（允许 {}）",
                SCREEN_TYPES.join(", ")
            ));
        }
        profile_patch.insert("screenType".to_string(), json!(screen_type));
    }
    if let Some(scenario_id) = &request.scenario_id {
        profile_patch.insert("scenarioId".to_string(), json!(scenario_id));
    }
    if let Some(surface) = &request.surface {
        profile_patch.insert("surface".to_string(), json!(surface));
    }
    if let Some(display_name) = &request.display_name {
        profile_patch.insert("displayName".to_string(), json!(display_name));
    }
    if let Some(screen_type) = profile_patch.get("screenType").and_then(Value::as_str) {
        if !SCREEN_TYPES.contains(&screen_type) {
            return Err(format!(
                "screenType 非法：{screen_type}（允许 {}）",
                SCREEN_TYPES.join(", ")
            ));
        }
    }
    let has_profile_patch = !profile_patch.is_empty();
    let has_leaf_patch = has_profile_patch || device_id_provided || invalid_at_provided;

    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("begin update tx: {error}"))?;
    if let Some(code) = code.as_deref() {
        // 带编码的更新先确认终端仍在（不在 ⇒ 交由调用方按 404 处理），再查重并排除自身；
        // 这样改成他人编码被拦，编码未变或仍是自身的更新放行。
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM isahl.zc_id_device WHERE id = $1 AND deleted_at IS NULL)",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| format!("find terminal for update: {error}"))?;
        if !exists {
            return Ok(None);
        }
        ensure_code_available(&mut tx, code, id).await?;
    }
    let base = sqlx::query(
        r#"UPDATE isahl.zc_id_device SET
             code = COALESCE($1, code),
             fk_user = CASE WHEN $2 THEN $3::bigint ELSE fk_user END,
             notice = COALESCE($4, notice),
             updated_at = NOW(),
             updated_by_id = $5
           WHERE id = $6 AND deleted_at IS NULL"#,
    )
    .bind(code.as_deref())
    .bind(fk_user_provided)
    .bind(fk_user)
    .bind(request.notice.as_deref())
    .bind(actor_id)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(|error| format!("update terminal base: {error}"))?;
    if base.rows_affected() == 0 {
        return Ok(None);
    }

    if has_leaf_patch {
        let leaf = sqlx::query(
            r#"UPDATE isahl."zc_id_devi-chess" SET
                 profile = CASE WHEN $1 THEN COALESCE(profile, '{}'::jsonb) || $2::jsonb ELSE profile END,
                 device_id = CASE WHEN $3 THEN $4::bigint ELSE device_id END,
                 invalid_at = CASE WHEN $5 THEN $6::timestamptz ELSE invalid_at END,
                 updated_at = NOW(),
                 updated_by_id = $7
               WHERE id = $8 AND deleted_at IS NULL"#,
        )
        .bind(has_profile_patch)
        .bind(Json(Value::Object(profile_patch)))
        .bind(device_id_provided)
        .bind(device_id)
        .bind(invalid_at_provided)
        .bind(invalid_at)
        .bind(actor_id)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|error| format!("update terminal leaf: {error}"))?;
        if leaf.rows_affected() == 0 {
            return Err("终端叶表缺失，无法更新展示字段".to_string());
        }
    }

    if request.display_name.is_some() {
        sqlx::query(
            r#"UPDATE isahl_auth.auth_users u SET
                 display_name = $1, updated_at = NOW(), updated_by_id = $2
               WHERE u.id = (
                   SELECT l.password_id FROM isahl."zc_id_devi-chess" l
                   WHERE l.id = $3 AND l.deleted_at IS NULL
               )"#,
        )
        .bind(request.display_name.as_deref())
        .bind(actor_id)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|error| format!("update terminal display name: {error}"))?;
    }

    tx.commit()
        .await
        .map_err(|error| format!("commit terminal update: {error}"))?;
    get_terminal(pool, &id.to_string()).await
}

pub async fn soft_delete_terminal(
    pool: &PgPool,
    id: &str,
    actor_id: i64,
) -> Result<Option<DeleteResult>, String> {
    let id_value = id
        .parse::<i64>()
        .map_err(|_| format!("terminal id 非法：{id}"))?;
    let deleted_at: Option<DateTime<Utc>> = sqlx::query_scalar(
        r#"UPDATE isahl.zc_id_device SET
             deleted_at = NOW(), deleted_by_id = $1, updated_by_id = $1, updated_at = NOW()
           WHERE id = $2 AND deleted_at IS NULL
           RETURNING deleted_at"#,
    )
    .bind(actor_id)
    .bind(id_value)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("soft delete terminal: {error}"))?;
    Ok(deleted_at.map(|deleted_at| DeleteResult {
        id: id_value.to_string(),
        deleted_at: deleted_at.to_rfc3339(),
        deleted_by: actor_id.to_string(),
    }))
}

fn row_to_terminal(row: &sqlx::postgres::PgRow) -> Result<TerminalRow, String> {
    use sqlx::Row;
    let profile = row
        .try_get::<Option<Json<Value>>, _>("profile")
        .map_err(|error| format!("profile decode: {error}"))?
        .map(|json| json.0)
        .unwrap_or_else(|| json!({}));
    Ok(TerminalRow {
        id: row.get::<i64, _>("id").to_string(),
        code: row
            .try_get::<Option<String>, _>("code")
            .map_err(|error| format!("code decode: {error}"))?
            .unwrap_or_default(),
        username: row
            .try_get::<Option<String>, _>("username")
            .map_err(|error| format!("username decode: {error}"))?,
        display_name: row
            .try_get::<Option<String>, _>("display_name")
            .map_err(|error| format!("display_name decode: {error}"))?,
        screen_type: profile
            .get("screenType")
            .and_then(Value::as_str)
            .map(str::to_string),
        scenario_id: profile
            .get("scenarioId")
            .and_then(Value::as_str)
            .map(str::to_string),
        surface: profile
            .get("surface")
            .and_then(Value::as_str)
            .map(str::to_string),
        invalid_at: row
            .try_get::<Option<DateTime<Utc>>, _>("invalid_at")
            .map_err(|error| format!("invalid_at decode: {error}"))?
            .map(|value| value.to_rfc3339()),
        device_id: row
            .try_get::<Option<i64>, _>("device_id")
            .map_err(|error| format!("device_id decode: {error}"))?
            .map(|value| value.to_string()),
        has_password: row.try_get::<bool, _>("has_password").unwrap_or(false),
        has_token: row.try_get::<bool, _>("has_token").unwrap_or(false),
        profile,
        created_by_id: row
            .try_get::<Option<i64>, _>("created_by_id")
            .map_err(|error| format!("created_by_id decode: {error}"))?
            .map(|value| value.to_string()),
        updated_by_id: row
            .try_get::<Option<i64>, _>("updated_by_id")
            .map_err(|error| format!("updated_by_id decode: {error}"))?
            .map(|value| value.to_string()),
        updated_at: row
            .try_get::<Option<DateTime<Utc>>, _>("updated_at")
            .map_err(|error| format!("updated_at decode: {error}"))?
            .map(|value| value.to_rfc3339()),
        online: false,
        status: "offline".to_string(),
        last_seen: None,
        live_client_id: None,
    })
}

async fn resolve_device_coords(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(i64, i64, i64), String> {
    let (scene, factor, function): (Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT \
           (SELECT id FROM isahl.zc_id_scene    WHERE code = $1 AND deleted_at IS NULL LIMIT 1), \
           (SELECT id FROM isahl.zc_id_factor   WHERE code = $2 AND deleted_at IS NULL LIMIT 1), \
           (SELECT id FROM isahl.zc_id_function WHERE code = $3 AND deleted_at IS NULL LIMIT 1)",
    )
    .bind(DEVICE_COORDS.0)
    .bind(DEVICE_COORDS.1)
    .bind(DEVICE_COORDS.2)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| format!("resolve device coordinates: {error}"))?;
    match (scene, factor, function) {
        (Some(scene), Some(factor), Some(function)) => Ok((scene, factor, function)),
        _ => Err(format!(
            "设备坐标未种子化：({}, {}, {})",
            DEVICE_COORDS.0, DEVICE_COORDS.1, DEVICE_COORDS.2
        )),
    }
}

/// 终端编码在活动行内唯一：命中其他未软删行即视为占用。查读基表 `isahl.zc_id_device`
/// 以覆盖全部设备子类；`exclude_id` 为正在写入的终端自身（注册新行时传 0）。
/// 只在服务层保证——数据库部分唯一索引属结构变更，归模型中心。
async fn ensure_code_available(
    tx: &mut sqlx::PgConnection,
    code: &str,
    exclude_id: i64,
) -> Result<(), String> {
    let taken: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM isahl.zc_id_device
                             WHERE code = $1 AND deleted_at IS NULL AND id <> $2)"#,
    )
    .bind(code)
    .bind(exclude_id)
    .fetch_one(tx)
    .await
    .map_err(|error| format!("check terminal code: {error}"))?;
    if taken {
        return Err(format!("终端编码已占用：{code}"));
    }
    Ok(())
}

fn parse_optional_id(value: Option<&str>, field: &str) -> Result<Option<i64>, String> {
    match value {
        Some(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<i64>()
            .map(Some)
            .map_err(|_| format!("{field} 必须是数字字符串")),
        _ => Ok(None),
    }
}

async fn hash_password(password: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        use argon2::password_hash::PasswordHasher;
        argon2::Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
            .map_err(|error| format!("argon2 hash: {error}"))
    })
    .await
    .map_err(|error| format!("password hash task: {error}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_screen_type() {
        assert!(SCREEN_TYPES.contains(&"soldier"));
        assert!(!SCREEN_TYPES.contains(&"tablet"));
    }

    #[test]
    fn parses_optional_ids() {
        assert_eq!(parse_optional_id(None, "id").unwrap(), None);
        assert_eq!(parse_optional_id(Some("42"), "id").unwrap(), Some(42));
        assert!(parse_optional_id(Some("x"), "id").is_err());
    }
}
