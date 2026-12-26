//! 想定当前指引（scenario-level current guidance）。
//!
//! 语义：一个想定只有**一份当前指引**，每次 PUT 整份覆盖（旧值不保留历史）。
//! 存储 = `isahl."zc_id_plan".exclude->'c4d'->'guidance'`（JSON；零 DDL）。
//! 时间戳/更新人由服务端盖写；本轮任务/座位按想定读取同一份指引。

use common::AliothError;
use serde::{Deserialize, Serialize};

/// 指引正文上限（字符数，trim 后）。
pub const MAX_TEXT_CHARS: usize = 4000;

/// `PUT /scenarios/{id}/guidance` 请求体。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuidanceInput {
    pub text: Option<String>,
    #[serde(default)]
    pub target_id: Option<String>,
    /// 可选的想定级标注（复用 mission annotation 形状与预算）。
    #[serde(default)]
    pub annotations: Option<serde_json::Value>,
}

/// 校验并规范化后的指引（`updatedAt` / `updatedBy` 由写径盖写）。
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedGuidance {
    pub text: String,
    pub target_id: Option<String>,
    pub annotations: Option<serde_json::Value>,
}

impl NormalizedGuidance {
    /// 落库/回包的 JSON 形态（`camelCase` + 服务端时间戳/更新人）。
    pub fn into_value(&self, updated_at: &str, updated_by: &str) -> serde_json::Value {
        serde_json::json!({
            "text": self.text,
            "targetId": self.target_id,
            "annotations": self.annotations,
            "updatedAt": updated_at,
            "updatedBy": updated_by,
        })
    }
}

/// 文本必填且 1..=4000 字符；标注可选但有界（复用 mission 图形预算）。
pub fn normalize(input: &GuidanceInput) -> Result<NormalizedGuidance, AliothError> {
    let text = input
        .text
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AliothError::BadRequest("guidance.text 不能为空".into()))?;
    let chars = text.chars().count();
    if chars > MAX_TEXT_CHARS {
        return Err(AliothError::BadRequest(format!(
            "guidance.text 超过上限 {MAX_TEXT_CHARS} 字（实际 {chars}）"
        )));
    }
    let target_id = input
        .target_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let annotations = match input.annotations.as_ref() {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => {
            crate::annotations::validate_annotations(value).map_err(|reason| {
                AliothError::BadRequest(format!("guidance.annotations 非法：{reason}"))
            })?;
            Some(value.clone())
        }
    };
    Ok(NormalizedGuidance {
        text: text.to_string(),
        target_id,
        annotations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(text: &str) -> GuidanceInput {
        GuidanceInput {
            text: Some(text.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn trims_text_and_target() {
        let normalized = normalize(&GuidanceInput {
            text: Some("  沿河谷向北推进  ".into()),
            target_id: Some("  42 ".into()),
            annotations: None,
        })
        .unwrap();
        assert_eq!(normalized.text, "沿河谷向北推进");
        assert_eq!(normalized.target_id.as_deref(), Some("42"));
        assert!(normalized.annotations.is_none());
    }

    #[test]
    fn rejects_blank_and_oversized_text() {
        assert!(normalize(&input("   ")).is_err());
        assert!(normalize(&GuidanceInput::default()).is_err());
        assert!(normalize(&input(&"x".repeat(MAX_TEXT_CHARS))).is_ok());
        assert!(normalize(&input(&"x".repeat(MAX_TEXT_CHARS + 1))).is_err());
    }

    #[test]
    fn validates_annotations_budget_and_nulls() {
        let arrow = json!([{
            "id": "a1", "kind": "arrow",
            "points": [{"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 10.0}]
        }]);
        let normalized = normalize(&GuidanceInput {
            text: Some("main effort".into()),
            target_id: None,
            annotations: Some(arrow.clone()),
        })
        .unwrap();
        assert_eq!(normalized.annotations, Some(arrow));
        let cleared = normalize(&GuidanceInput {
            text: Some("main effort".into()),
            target_id: None,
            annotations: Some(serde_json::Value::Null),
        })
        .unwrap();
        assert!(cleared.annotations.is_none());
        let bad = normalize(&GuidanceInput {
            text: Some("main effort".into()),
            target_id: None,
            annotations: Some(json!([{"id": "x", "kind": "missile", "points": []}])),
        });
        assert!(bad.is_err());
    }

    #[test]
    fn stamps_server_metadata() {
        let value = normalize(&input("hold ridge"))
            .unwrap()
            .into_value("2026-12-08T00:00:00Z", "user:7:alice");
        assert_eq!(value["text"], json!("hold ridge"));
        assert_eq!(value["updatedAt"], json!("2026-12-08T00:00:00Z"));
        assert_eq!(value["updatedBy"], json!("user:7:alice"));
        assert_eq!(value["targetId"], serde_json::Value::Null);
        assert_eq!(value["annotations"], serde_json::Value::Null);
    }
}
