//! Excel 日期序列号 / ISO 日期判据——**唯一实现**（2026-10-11 双线收敛）。
//!
//! 此前 SE sap-execution 持有参照实现（源自 2026-09-24 `1657440` 的手工移植，ns 间逐仓
//! 复制）；现下沉 Framework/common 供各 ns 消费（`fix-sap-excel-date-serial` change 的
//! 共享基座）。口径：基准 **1899-12-30**（与 calamine / Excel 显示一致：45292 → 2024-01-01）；
//! 范围限定 1900-01-01..9999-12-31，越界视为「不是日期」。

/// 严格 `YYYY-MM-DD` 形状校验（chrono 解析对非补零月份/日过宽，故先校验字节形状）。
pub fn is_iso_date(v: &str) -> bool {
    let b = v.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..].iter().all(u8::is_ascii_digit)
        && chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok()
}

/// Excel 日期序列号 → ISO 日期（基准 1899-12-30；SAP 导出数字单元格如 45674 → 2025-01-17）。
pub fn serial_to_iso(serial: f64) -> Option<String> {
    if !serial.is_finite() || !(1.0..=2_958_465.0).contains(&serial) {
        return None;
    }
    chrono::NaiveDate::from_ymd_opt(1899, 12, 30)?
        .checked_add_signed(chrono::Duration::days(serial.trunc() as i64))
        .map(|d| d.format("%Y-%m-%d").to_string())
}

/// 过账日期单元格归一：已是 ISO 原样；纯数字（可带小数）尝试序列号；其余原样返回
/// （仍走 [`is_iso_date`] 严格校验 ⇒ 保持 fail-loud，不静默落成导入当天）。
pub fn normalize_date_cell(v: String) -> String {
    let t = v.trim();
    if t.is_empty() || is_iso_date(t) {
        return v;
    }
    if !t.bytes().all(|c| c.is_ascii_digit() || c == b'.') {
        return v;
    }
    match t.parse::<f64>().ok().and_then(serial_to_iso) {
        Some(iso) => iso,
        None => v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_probes() {
        assert_eq!(serial_to_iso(45292.0).as_deref(), Some("2024-01-01"));
        assert_eq!(serial_to_iso(45674.0).as_deref(), Some("2025-01-17"));
        assert_eq!(serial_to_iso(1.0).as_deref(), Some("1899-12-31"));
        assert_eq!(serial_to_iso(0.0), None, "下界外");
        assert_eq!(serial_to_iso(2_958_466.0), None, "上界外");
        assert_eq!(serial_to_iso(f64::NAN), None);
        assert_eq!(
            serial_to_iso(45292.75).as_deref(),
            Some("2024-01-01"),
            "小数截断"
        );
    }

    #[test]
    fn iso_shape_probes() {
        assert!(is_iso_date("2024-01-01"));
        assert!(!is_iso_date("2024-1-1"), "非补零过宽形态拒绝");
        assert!(!is_iso_date("2024-13-01"));
        assert!(!is_iso_date("20240101"));
    }

    #[test]
    fn normalize_probes() {
        assert_eq!(normalize_date_cell("2024-01-01".into()), "2024-01-01");
        assert_eq!(normalize_date_cell("45292".into()), "2024-01-01");
        assert_eq!(normalize_date_cell("45292.5".into()), "2024-01-01");
        assert_eq!(
            normalize_date_cell("abc".into()),
            "abc",
            "非数字原样(fail-loud 由调用方校验)"
        );
        assert_eq!(normalize_date_cell(String::new()), "");
    }
}
