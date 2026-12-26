//! 全链 JSON 回放导出与只读回放视图（缺项/篡改 ⇒ 显式失败）。

use common::AliothError;
use sqlx::PgPool;

use crate::models::ReplayRecord;
use crate::repositories::read_entity;

const PACKAGE_KEYS: [&str; 4] = ["formatVersion", "scenarioId", "objects", "timeline"];

/// 导出：按 scenarioId 收集全链对象与时间线，落 C4D-RPL 行。
pub async fn export(
    pool: &PgPool,
    user_id: i64,
    scenario_id: i64,
) -> Result<serde_json::Value, AliothError> {
    crate::replay_export::export(pool, user_id, scenario_id).await
}

fn verify(package: &serde_json::Value) -> Result<(), AliothError> {
    let obj = package
        .as_object()
        .ok_or_else(|| AliothError::Conflict("回放包被篡改：载荷不是 JSON 对象".to_string()))?;
    for key in PACKAGE_KEYS {
        if !obj.contains_key(key) {
            return Err(AliothError::Conflict(format!(
                "回放包缺项/被篡改：缺少 {key}"
            )));
        }
    }
    let timeline = obj["timeline"]
        .as_array()
        .ok_or_else(|| AliothError::Conflict("回放包 timeline 不是数组".to_string()))?;
    let objects = obj["objects"]
        .as_object()
        .ok_or_else(|| AliothError::Conflict("回放包 objects 不是对象".to_string()))?;
    let mut ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for item in objects.values() {
        if let Some(list) = item.as_array() {
            for row in list {
                if let Some(id) = row.get("id") {
                    ids.insert(id.to_string());
                }
            }
        }
    }
    for entry in timeline {
        let id = entry.get("id").cloned().unwrap_or(serde_json::Value::Null);
        if id.is_null() || !ids.contains(&id.to_string()) {
            return Err(AliothError::Conflict(format!(
                "回放包缺项/被篡改：时间线条目 {id} 无对应对象"
            )));
        }
    }
    Ok(())
}

/// 只读回放视图：校验通过后才返回（篡改/缺项显式 409）。
pub async fn view(pool: &PgPool, replay_id: i64) -> Result<serde_json::Value, AliothError> {
    let record = read_entity::<ReplayRecord>(pool, replay_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("replay {replay_id} 不存在")))?;
    let payload = record
        .payload
        .ok_or_else(|| AliothError::Conflict("回放包缺项：载荷为空".to_string()))?;
    let package = payload
        .get("package")
        .cloned()
        .ok_or_else(|| AliothError::Conflict("回放包缺项：缺少 package".to_string()))?;
    verify(&package)?;
    // 带哈希的回放包：内容被改动（结构仍在）也必须显式失败。
    if let Some(expected) = package.get("contentHash").and_then(|value| value.as_str()) {
        let actual = crate::replay_export::content_hash(pool, &package).await?;
        if actual != expected {
            return Err(AliothError::Conflict(
                "回放包被篡改：内容哈希不匹配".to_string(),
            ));
        }
    }
    Ok(serde_json::json!({
        "replayId": replay_id.to_string(),
        "readOnly": true,
        "scenarioId": record.scenario_id,
        "contentHash": package["contentHash"],
        "package": package,
        "timeline": package["timeline"],
    }))
}

/// 直接校验已存载荷（供测试注入篡改包）。
pub fn verify_package(package: &serde_json::Value) -> Result<(), AliothError> {
    verify(package)
}
