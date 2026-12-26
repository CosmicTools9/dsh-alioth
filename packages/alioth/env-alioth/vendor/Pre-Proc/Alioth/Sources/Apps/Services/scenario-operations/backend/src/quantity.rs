//! 计量与回环缺口：同单位/可换算严格比较；不可换算 ⇒ 拒绝，不做异质相减。

use common::AliothError;
use rust_decimal::Decimal;
use sqlx::PgPool;
use std::str::FromStr;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quantity {
    /// 回传类型（`detection` / `bda` / `delivery` 等）。
    pub kind: String,
    pub value: Decimal,
    /// `zc_id_unit` code。
    pub unit: String,
}

/// 解析 `[{type, value, unit}]`；坏形状 fail-closed。
pub fn parse_quantities(v: Option<&serde_json::Value>) -> Result<Vec<Quantity>, AliothError> {
    let Some(serde_json::Value::Array(items)) = v else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let obj = item
            .as_object()
            .ok_or_else(|| AliothError::BadRequest("quantity 必须是对象数组".into()))?;
        let kind = obj
            .get("type")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| AliothError::BadRequest("quantity 缺 type".into()))?
            .to_string();
        let raw = obj
            .get("value")
            .ok_or_else(|| AliothError::BadRequest(format!("quantity {kind} 缺 value")))?;
        let value = match raw {
            serde_json::Value::Number(n) => Decimal::from_str(&n.to_string()).ok(),
            serde_json::Value::String(s) => Decimal::from_str(s.trim()).ok(),
            _ => None,
        }
        .ok_or_else(|| AliothError::BadRequest(format!("quantity {kind} value 非十进制数")))?;
        let unit = obj
            .get("unit")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| AliothError::BadRequest(format!("quantity {kind} 缺 unit")))?
            .to_string();
        out.push(Quantity { kind, value, unit });
    }
    Ok(out)
}

/// 单值换算到目标单位：同单位直通；否则查 `zc_id_rate`（`<from>/<to>`，或反向）。
/// 无换算行 ⇒ 拒绝（异质量不得强行相减）。
pub async fn convert(
    pool: &PgPool,
    q: &Quantity,
    target_unit: &str,
) -> Result<Decimal, AliothError> {
    if q.unit == target_unit {
        return Ok(q.value);
    }
    let forward = format!("{}/{}", q.unit, target_unit);
    let row: Option<(Option<Decimal>, Option<Decimal>)> = sqlx::query_as(
        r#"SELECT multiply, division FROM isahl."zc_id_rate" WHERE code = $1 AND deleted_at IS NULL ORDER BY id DESC LIMIT 1"#,
    )
    .bind(&forward)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    if let Some((Some(multiply), _)) = row {
        return Ok(q.value * multiply);
    }
    if let Some((_, Some(division))) = row {
        if division != Decimal::ZERO {
            return Ok(q.value / division);
        }
    }
    let reverse = format!("{target_unit}/{}", q.unit);
    let row: Option<(Option<Decimal>, Option<Decimal>)> = sqlx::query_as(
        r#"SELECT multiply, division FROM isahl."zc_id_rate" WHERE code = $1 AND deleted_at IS NULL ORDER BY id DESC LIMIT 1"#,
    )
    .bind(&reverse)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    if let Some((Some(multiply), _)) = row {
        if multiply != Decimal::ZERO {
            return Ok(q.value / multiply);
        }
    }
    if let Some((_, Some(division))) = row {
        if division != Decimal::ZERO {
            return Ok(q.value * division);
        }
    }
    Err(AliothError::BadRequest(format!(
        "单位 {} → {target_unit} 不可换算（无 zc_id_rate 换算行）⇒ 拒绝计算缺口",
        q.unit
    )))
}

/// 必要回传类型（按交换类型；未知类型 ⇒ 空，调用方显式报错）。
pub fn required_types(exchange_type: &str) -> &'static [&'static str] {
    match exchange_type {
        "perception" => &["detection"],
        "fire" => &["bda"],
        "support" => &["delivery"],
        _ => &[],
    }
}
