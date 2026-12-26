//! ns 名判据（`^[A-Z][a-zA-Z0-9-]*$`）——**唯一实现**（2026-10-11 双线收敛）。
//!
//! 此前该判据在 app-agent（normalize_namespace / evaluate / debugger）、meta-backend
//! （evo_agent::publish）、Gateway（files handlers）各持一份字符级副本；TS/JS 面另有
//! 4 处正则副本（check-ports-conf / check-sso-mode-conf / CreateAppModal / prototype-tool，
//! 由 `scripts/check/check-ns-name-single-source.ts` 跨面锁死等值）。
//! canonical 正本 = `scripts/schema/module.schema.json` 的 namespace pattern（app-agent
//! evaluate.rs 对本常量与 schema pattern 做运行期互锁）。
//! 字符级判定（NO_REGEX 规约：判据非结构化解析）。

/// ns 名 pattern 文本（与 schema 声明逐字一致；跨语言门禁比对锚点）
pub const NS_NAME_PATTERN: &str = "^[A-Z][a-zA-Z0-9-]*$";

/// 严格判定：首字符大写字母，其余为字母/数字/连字符；空串非法。
pub fn is_valid_ns_name(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_uppercase() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_and_invalid_probes() {
        for ok in [
            "WZ",
            "Alioth",
            "AVIC-CAASEC",
            "Cosmic-Tools",
            "SE",
            "A1",
            "Ns-X",
        ] {
            assert!(is_valid_ns_name(ok), "{ok} 应合法");
        }
        for bad in [
            "", "wz", "WZ_", "_WZ", "WZ X", "WZ空格", "1WZ", "-WZ", "WZ/", "../WZ", "WZ\n",
        ] {
            assert!(
                !is_valid_ns_name(bad),
                "{bad:?} 应非法（防跨租户/路径穿越）"
            );
        }
    }
}
