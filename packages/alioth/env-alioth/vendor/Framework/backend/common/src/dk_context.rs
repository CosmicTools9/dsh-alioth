//! 本体坐标上下文（DkContext）
//!
//! 记录级本体三维坐标 `dk_scene / dk_factor / dk_function`。
//! **写径坐标唯一来源 = 实体静态声明（`AliothDbEntity::DK_*`，code 形态）**——
//! 运行时经 `ontology_binding::resolve` 以 code 解析 ZUID（BACKEND_FRAMEWORK §7.3.3
//! 2026-08-12 裁定：禁硬编码 ZUID；code 跨 dev/pre/prod 稳定）。
//!
//! 设计约束（change forbid-empty-coordinates）：
//! - **空坐标禁止**：持有 dk 列的实体写径 MUST 解析出完整三元组，否则拒绝写入
//!   （`crud::handler::resolve_dk_ctx` fail-closed；旧 warn+NULL 行为已移除）
//! - 旧请求头坐标旁路已整体移除——coordinates 不是前端请求数据，不作为运行时传值源
//!   （防复引门禁：`scripts/check/check-no-x-alioth-coord.ts`）
//! - 解析值必须为正 ZUID（`is_valid`），零/负视为非法、拒绝写入

use crate::error::AliothError;

/// 本体三维坐标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DkContext {
    pub dk_scene: i64,
    pub dk_factor: i64,
    pub dk_function: i64,
}

/// 实体坐标声明完整性裁决（纯函数；空坐标禁止的第一道闸）。
///
/// 任一维度缺失/残缺 → `Err`（调用方 MUST 拒绝写入，不得回退 NULL）。
/// 输入取自 `AliothDbEntity::DK_SCENE/DK_FACTOR/DK_FUNCTION`（`Option<&'static str>`，code 形态）。
pub fn require_full_declaration(
    scene: Option<&'static str>,
    factor: Option<&'static str>,
    function: Option<&'static str>,
) -> Result<(&'static str, &'static str, &'static str), AliothError> {
    match (scene, factor, function) {
        (Some(s), Some(f), Some(u)) => Ok((s, f, u)),
        _ => {
            let missing = [
                ("scene", scene.is_none()),
                ("factor", factor.is_none()),
                ("function", function.is_none()),
            ]
            .into_iter()
            .filter_map(|(k, miss)| miss.then_some(k))
            .collect::<Vec<_>>()
            .join("/");
            Err(AliothError::BadRequest(format!(
                "坐标缺失：DK_* 声明残缺（缺 {missing}）——空坐标禁止（forbid-empty-coordinates），写径拒绝；坐标语义归模型中心裁决"
            )))
        }
    }
}

impl DkContext {
    /// 从实体声明解析出的 ZUID 三元组构造（唯一通道）。
    ///
    /// 三个坐标均为正 → `Some`；任一缺失或非正 → `None`
    /// （调用方 MUST 拒绝写入，见 `crud::handler::resolve_dk_ctx`）。
    pub fn from_declared(
        scene: Option<i64>,
        factor: Option<i64>,
        function: Option<i64>,
    ) -> Option<Self> {
        let ctx = Self {
            dk_scene: scene?,
            dk_factor: factor?,
            dk_function: function?,
        };
        ctx.is_valid().then_some(ctx)
    }

    /// 验证三个 ZUID 均非零。
    pub fn is_valid(&self) -> bool {
        self.dk_scene > 0 && self.dk_factor > 0 && self.dk_function > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── require_full_declaration（空坐标禁止第一道闸）──

    #[test]
    fn require_rejects_missing_declaration() {
        assert!(require_full_declaration(None, None, None).is_err());
    }

    #[test]
    fn require_rejects_partial_declaration() {
        assert!(require_full_declaration(Some("YA"), None, None).is_err());
        assert!(require_full_declaration(Some("YA"), Some("FBA"), None).is_err());
        // 错误信息点名缺失维（可定位修复面）
        let err = require_full_declaration(Some("YA"), None, Some("↓_EE")).unwrap_err();
        assert!(
            err.to_string().contains("factor"),
            "应点名缺失维 factor：{err}"
        );
    }

    #[test]
    fn require_accepts_full_declaration() {
        let (s, f, u) = require_full_declaration(Some("YA"), Some("FBA"), Some("↓_EE")).unwrap();
        assert_eq!((s, f, u), ("YA", "FBA", "↓_EE"));
    }

    // ── from_declared（解析后 ZUID 收口）──

    #[test]
    fn test_from_declared_all_some() {
        let ctx = DkContext::from_declared(Some(1), Some(2), Some(3)).unwrap();
        assert_eq!(
            ctx,
            DkContext {
                dk_scene: 1,
                dk_factor: 2,
                dk_function: 3,
            }
        );
    }

    #[test]
    fn test_from_declared_partial_declaration_is_none() {
        // 只解析出部分 → 无完整坐标（调用方 MUST 拒绝写入，不得回退 NULL）
        assert!(DkContext::from_declared(Some(1), None, None).is_none());
        assert!(DkContext::from_declared(Some(1), Some(2), None).is_none());
        assert!(DkContext::from_declared(None, None, None).is_none());
    }

    #[test]
    fn test_from_declared_non_positive_is_none() {
        assert!(DkContext::from_declared(Some(0), Some(2), Some(3)).is_none());
        assert!(DkContext::from_declared(Some(-1), Some(2), Some(3)).is_none());
    }
}
