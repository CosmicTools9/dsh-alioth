//! 判决执行参数（add-ngac-decision-params）——「判决 = 结论 + 可执行参数」。
//!
//! 本模块是参数结构与合并语义的**单源**（纯函数形态，与 crate 纪律一致：
//! MUST NOT 依赖 sqlx/actix/tokio）。设计对齐 NocoBase ACL「权限 = 参数改写」：
//! 判决携带可执行参数（行级范围 / 字段白名单），消费方在查询构造层物理合并，
//! 行级/字段级授权在同一机制下实现且不可被请求放大。
//!
//! 语义约定：
//! - **行级范围 = 合取（AND）**：多源（PDP 载荷、注册表钉死参数、未来策略面）合一
//!   即合取拼接；`Ids` 合取规范化（不限丢弃 / 相交 / 空集恒零行短路）。
//! - **字段白名单 = 交集**：`None` = 不限；`All`（承接 `read:*`）与列集相交 = 列集。
//! - **Rhai 谓词**：唯一文法（expression-engine 红线）——内存求值 fail-closed，
//!   MUST NOT 直接翻译为 SQL；声明式 `Condition` 才是受控 SQL 谓词段承载位。
//! - deny 判决 MUST NOT 携带放行性 params（空载荷 = [`DecisionParams::is_empty`]）。

use serde::{Deserialize, Serialize};

/// 判决执行参数载荷。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionParams {
    /// 行级范围合取（空合取 = 不限行）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub row_scope: Vec<RowScopeConjunct>,
    /// 字段级白名单（None = 不限列）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_scope: Option<FieldScope>,
}

/// 行级范围合取原子。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RowScopeConjunct {
    /// 显式 id 集——承接既有 `visible_ids` 三态语义：
    /// `None` = 不限（admin/bootstrap）、`Some(空集)` = 零行（fail-close）、
    /// `Some(集)` = 仅可见这些行（RLS 下推 `id = ANY(...)`，schedule-rls 样板）
    Ids {
        #[serde(default)]
        ids: Option<Vec<i64>>,
    },
    /// 声明式字段条件——受控 SQL 谓词段承载位（列名 + 白名单算子 + 参数绑定值）；
    /// 服务端钉死参数（fixed-params）的声明形态
    Condition {
        field: String,
        op: ConditionOp,
        value: serde_json::Value,
    },
    /// Rhai 谓词——内存求值 fail-closed（求值失败/未知键 ⇒ 判不满足）；
    /// MUST NOT 直接翻译为 SQL（唯一文法红线）
    RhaiPredicate { expr: String },
}

/// 声明式条件的受控算子白名单（SQL 谓词段映射只允许这些算子）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionOp {
    Eq,
    Ne,
    In,
    Gt,
    Gte,
    Lt,
    Lte,
}

/// 字段级白名单。`All` = 通配（承接列权利 `read:*`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldScope {
    All,
    Columns(Vec<String>),
}

impl DecisionParams {
    /// 空载荷判定（deny 判决 ⇒ MUST 为空）。
    pub fn is_empty(&self) -> bool {
        self.row_scope.is_empty() && self.field_scope.is_none()
    }

    /// 行级范围 AND 合一（多源合一单源实现）：
    /// - `Ids` 合取规范化：`None`（不限）丢弃；多个 `Some` 求交（保前者序）；
    ///   任一空集 ⇒ 恒零行短路；全部不限 ⇒ 不产出合取（行级无约束）；
    /// - `Condition` / `RhaiPredicate` 原样追加（语义 = 与其余合取 AND）。
    pub fn merge_row_scope(
        a: Vec<RowScopeConjunct>,
        b: Vec<RowScopeConjunct>,
    ) -> Vec<RowScopeConjunct> {
        let mut ids_acc: Option<Option<Vec<i64>>> = None; // None = 未见 Ids 合取
        let mut rest: Vec<RowScopeConjunct> = Vec::new();
        for conjunct in a.into_iter().chain(b) {
            match conjunct {
                RowScopeConjunct::Ids { ids } => {
                    ids_acc = Some(match ids_acc {
                        None => ids,
                        Some(acc) => match (acc, ids) {
                            // 两侧皆显式集 ⇒ 求交；空集与任意相交保持空集（恒零行）
                            (Some(x), Some(y)) => {
                                Some(x.into_iter().filter(|i| y.contains(i)).collect())
                            }
                            // 不限 × 显式集 = 显式集
                            (Some(x), None) | (None, Some(x)) => Some(x),
                            (None, None) => None,
                        },
                    });
                }
                other => rest.push(other),
            }
        }
        let mut out = Vec::new();
        if let Some(Some(inter)) = ids_acc {
            out.push(RowScopeConjunct::Ids { ids: Some(inter) });
        }
        out.extend(rest);
        out
    }

    /// 字段白名单交集：`None` = 不限；`All` 与列集相交 = 列集；两列集按前者序求交。
    pub fn intersect_field_scope(
        a: Option<FieldScope>,
        b: Option<FieldScope>,
    ) -> Option<FieldScope> {
        match (a, b) {
            (None, x) => x,
            (x, None) => x,
            (Some(FieldScope::All), x) => x,
            (x, Some(FieldScope::All)) => x,
            (Some(FieldScope::Columns(a)), Some(FieldScope::Columns(b))) => Some(
                FieldScope::Columns(a.into_iter().filter(|c| b.contains(c)).collect()),
            ),
        }
    }

    /// 字段白名单交集合并进 self（消费面便捷形态）。
    pub fn intersect_field_scope_with(&mut self, other: Option<FieldScope>) {
        self.field_scope = Self::intersect_field_scope(self.field_scope.take(), other);
    }

    /// 行级合取中全部 Rhai 谓词的内存求值（fail-closed；消费面 = 内层行级判定）。
    ///
    /// 语义：
    /// - 只求值 [`RowScopeConjunct::RhaiPredicate`] 合取——`Ids` 由查询层承载
    ///   （RLS 下推），`Condition` 由受控 SQL 构造器承载（common::visibility），
    ///   两者不在内存面判定；
    /// - 任一 Rhai 谓词求值为 false ⇒ false（合取语义）；
    /// - `rhai_eval` 未注入 / 求值异常 ⇒ **false**（fail-closed，MUST NOT 放行）；
    /// - 空 Rhai 合取集 ⇒ true（无可判定项，交由其他承载位）。
    pub fn rhai_conjuncts_allow(&self, ctx: &crate::ConditionContext) -> bool {
        for conjunct in &self.row_scope {
            if let RowScopeConjunct::RhaiPredicate { expr } = conjunct {
                match ctx.rhai_eval.as_ref() {
                    Some(eval) => {
                        if !eval(expr, ctx) {
                            return false;
                        }
                    }
                    // fail-closed：宿主未注入求值器 ⇒ 谓词不可判定 ⇒ 拒
                    None => return false,
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: Option<&[i64]>) -> RowScopeConjunct {
        RowScopeConjunct::Ids {
            ids: v.map(|s| s.to_vec()),
        }
    }

    #[test]
    fn merge_ids_intersect_keeps_first_order() {
        let a = vec![ids(Some(&[3, 1, 2]))];
        let b = vec![ids(Some(&[2, 4, 1]))];
        let merged = DecisionParams::merge_row_scope(a, b);
        let expected: Vec<i64> = vec![3, 1, 2]
            .into_iter()
            .filter(|i| [2i64, 4, 1].contains(i))
            .collect();
        assert_eq!(merged, vec![ids(Some(&expected))]);
    }

    #[test]
    fn merge_empty_set_short_circuits_to_zero_rows() {
        let a = vec![ids(Some(&[1, 2]))];
        let b = vec![ids(Some(&[]))];
        let merged = DecisionParams::merge_row_scope(a, b);
        assert_eq!(merged, vec![ids(Some(&[]))], "空集 × 任意 = 恒零行");
    }

    #[test]
    fn merge_unrestricted_drops_out() {
        let a = vec![ids(None)];
        let b = vec![ids(Some(&[7]))];
        assert_eq!(DecisionParams::merge_row_scope(a, b), vec![ids(Some(&[7]))]);
        // 全部不限 ⇒ 空合取（行级无约束）
        assert!(DecisionParams::merge_row_scope(vec![ids(None)], vec![ids(None)]).is_empty());
    }

    #[test]
    fn merge_keeps_condition_and_rhai_as_conjuncts() {
        let a = vec![RowScopeConjunct::Condition {
            field: "tenant_id".into(),
            op: ConditionOp::Eq,
            value: serde_json::json!(5),
        }];
        let b = vec![RowScopeConjunct::RhaiPredicate {
            expr: "user_id == created_by".into(),
        }];
        let merged = DecisionParams::merge_row_scope(a, b);
        assert_eq!(merged.len(), 2, "非 Ids 合取原样保留（AND 语义）");
    }

    #[test]
    fn field_scope_intersect_semantics() {
        assert_eq!(
            DecisionParams::intersect_field_scope(None, Some(FieldScope::All)),
            Some(FieldScope::All)
        );
        assert_eq!(
            DecisionParams::intersect_field_scope(Some(FieldScope::All), None),
            Some(FieldScope::All),
            "通配 × 无约束 = 通配（All 是显式全列集，非「无字段约束」）"
        );
        assert_eq!(
            DecisionParams::intersect_field_scope(
                Some(FieldScope::All),
                Some(FieldScope::Columns(vec!["a".into(), "b".into()]))
            ),
            Some(FieldScope::Columns(vec!["a".into(), "b".into()]))
        );
        assert_eq!(
            DecisionParams::intersect_field_scope(
                Some(FieldScope::Columns(vec![
                    "a".into(),
                    "b".into(),
                    "c".into()
                ])),
                Some(FieldScope::Columns(vec![
                    "b".into(),
                    "c".into(),
                    "d".into()
                ]))
            ),
            Some(FieldScope::Columns(vec!["b".into(), "c".into()])),
            "列集交集保前者序"
        );
    }

    #[test]
    fn params_serde_roundtrip_and_skip_empty() {
        let empty = DecisionParams::default();
        let json = serde_json::to_value(&empty).unwrap();
        assert_eq!(
            json,
            serde_json::json!({}),
            "空载荷序列化为空对象（wire 精简）"
        );

        let full = DecisionParams {
            row_scope: vec![RowScopeConjunct::Condition {
                field: "tenant_id".into(),
                op: ConditionOp::Eq,
                value: serde_json::json!(5),
            }],
            field_scope: Some(FieldScope::All),
        };
        let json = serde_json::to_value(&full).unwrap();
        let back: DecisionParams = serde_json::from_value(json).unwrap();
        assert_eq!(back, full);
    }

    #[test]
    fn deny_payload_must_be_empty() {
        // 判决 deny ⇒ params MUST 为空（is_empty 判据供 PDP/PEP 断言）
        assert!(DecisionParams::default().is_empty());
        assert!(!DecisionParams {
            row_scope: vec![ids(Some(&[1]))],
            field_scope: None,
        }
        .is_empty());
    }
}
