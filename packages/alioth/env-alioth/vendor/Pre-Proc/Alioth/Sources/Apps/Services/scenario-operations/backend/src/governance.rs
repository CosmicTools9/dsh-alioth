//! 任务摘要（`notice`）写入规则：人可读、可判断，不能是编号/标识串。
//!
//! 本模块不再持有状态机/状态准入：状态约束已整体移除，状态字段只是既有
//! lifecycle 桥的只读投影。

use common::AliothError;

/// 校验任务摘要：非空、非编号形态、且不等于任务 code。
pub fn validate_mission_notice(
    notice: Option<&str>,
    code: Option<&str>,
) -> Result<String, AliothError> {
    let Some(raw) = notice else {
        return Err(AliothError::BadRequest(
            "任务摘要（notice）不能为空：请填写人可读的任务描述".into(),
        ));
    };
    let text = raw.trim();
    if text.is_empty() {
        return Err(AliothError::BadRequest(
            "任务摘要（notice）不能为空：请填写人可读的任务描述".into(),
        ));
    }
    if let Some(code) = code.map(str::trim).filter(|value| !value.is_empty()) {
        if text.eq_ignore_ascii_case(code) {
            return Err(AliothError::BadRequest(
                "任务摘要不能等同于任务编号：请填写人可读的任务描述".into(),
            ));
        }
    }
    if looks_like_code(text) {
        return Err(AliothError::BadRequest(format!(
            "任务摘要不能是编号/标识串（\"{text}\"）：请填写人可读、可判断的任务描述"
        )));
    }
    Ok(text.to_string())
}

/// 编号形态：纯 ASCII、无空白，且含数字（如 `MSN-5501`、`C4D-MSN-123`、`123456`）。
/// 含空格的可读英文标题（如 `Seize ridge 850m`）与中文摘要不受影响。
fn looks_like_code(text: &str) -> bool {
    if !text.is_ascii() || text.chars().any(char::is_whitespace) {
        return false;
    }
    let has_digit = text.chars().any(|c| c.is_ascii_digit());
    let id_chars = text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'));
    has_digit && id_chars
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mission_notice_accepts_readable_text() {
        assert!(validate_mission_notice(Some("前出查明丙谷地纵队"), None).is_ok());
        assert!(validate_mission_notice(Some("Seize ridge 850m"), None).is_ok());
        assert_eq!(
            validate_mission_notice(Some("  火力压制 A-01  "), None).unwrap(),
            "火力压制 A-01"
        );
    }

    #[test]
    fn mission_notice_rejects_codes_and_blanks() {
        for code_like in ["MSN-5501", "C4D-MSN-123", "123456", "abc123"] {
            assert!(
                validate_mission_notice(Some(code_like), None).is_err(),
                "{code_like} 应被拒绝"
            );
        }
        assert!(validate_mission_notice(None, None).is_err());
        assert!(validate_mission_notice(Some("   "), None).is_err());
        assert!(
            validate_mission_notice(Some("C4D-MSN-1"), Some("C4D-MSN-1")).is_err(),
            "notice 等同于 code 应被拒绝"
        );
    }
}
