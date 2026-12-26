//! ns 组合根 hook 的**空集默认**单源（2026-10-12 留置清单清空）。
//!
//! `public_noauth_paths` / `wechat_miniapp_drivers` 是 ns 差异 seam（模板 main.rs 经
//! `ns_wiring::` 调用，各 ns 仓 lib.rs 自持实现）——有实值的 ns（WZ FSSC 回调、
//! Cosmic feature 门控小程序）保留自持；**空集 ns 的默认实现收敛到此单源**，其 lib.rs
//! 一行委托（此前 3 仓各持一份 10 行 doc+骨架逐字副本）。

/// 默认空集：无 ns 自有免鉴权路径（平台内置公开面由模板 `platform_public_noauth_paths` 另持）。
pub fn empty_noauth_paths() -> Vec<String> {
    Vec::new()
}

/// 默认空集：无小程序登录来源 ⇒ SSO 注册表为空 ⇒ 任意 `fromType` 400 INVALID_FROM_TYPE
/// （fail-closed，见模板 main.rs 的 wechat-miniapp 扩展点契约）。
pub fn empty_wechat_miniapp_drivers() -> Vec<Box<dyn common::WechatMiniappLogin>> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_empty() {
        assert!(empty_noauth_paths().is_empty());
        assert!(empty_wechat_miniapp_drivers().is_empty());
    }
}
