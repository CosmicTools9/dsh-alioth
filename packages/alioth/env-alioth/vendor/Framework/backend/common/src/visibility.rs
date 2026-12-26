//! 行级可见性谓词（`RequestContext.visible_resource_ids` 的**唯一解释器**）。
//!
//! 契约（与 `NGAC_SPEC` §6.2 / crud 行级过滤 / NS 计算端点逐字一致）：
//! - 键缺失 / 无 `RequestContext` ⇒ [`RlsPredicate::Unrestricted`]（无约束，向后兼容）；
//! - `Some([])`（显式空授权）⇒ [`RlsPredicate::Empty`]（恒零行）；
//! - `Some(ids)` ⇒ [`RlsPredicate::In`]（行级过滤集）。
//!
//! 责任界：本模块**只解释 PED 已注入的判定结果**，MUST NOT 自行发起 PDP 决策
//! （判定与 fail-close 归 PEP；change `add-pep-id-suffix-enrich-injection`）。
//!
//! 为什么在 `common`：`visible_resource_ids` 字段本身在本 crate（`context.rs`），
//! 其语义解释与字段同源；NS 计算端点（时间序 / 因果图 / 精度）此前各持一份同构副本，
//! 新消费者 MUST 复用本模块而非再造第三份。

use std::collections::HashSet;

use crate::RequestContext;

/// 行级可见性谓词三态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RlsPredicate {
    /// 缺键 / 无上下文 ⇒ 无约束（全量，向后兼容）。
    Unrestricted,
    /// 显式空授权集 ⇒ 恒零行。
    Empty,
    /// 行级可见 id 集。
    In(Vec<i64>),
}

/// 纯函数：id 集合形态 → 谓词三态（映射核心，可单测）。
pub fn predicate_from_ids(visible: Option<&Vec<i64>>) -> RlsPredicate {
    match visible {
        None => RlsPredicate::Unrestricted,
        Some(ids) if ids.is_empty() => RlsPredicate::Empty,
        Some(ids) => RlsPredicate::In(ids.clone()),
    }
}

/// 从请求上下文取指定资源类型的谓词（`ctx = None` ⇒ `Unrestricted`）。
pub fn predicate_for(ctx: Option<&RequestContext>, type_name: &str) -> RlsPredicate {
    predicate_from_ids(ctx.and_then(|ctx| ctx.get_visible_resource_ids(type_name)))
}

/// 纯函数：内存行按谓词保留（`id_of` 取行 id；相对顺序稳定）。
///
/// - `Unrestricted` ⇒ 原样保留；`Empty` ⇒ 全丢弃；`In(ids)` ⇒ 保留 `id ∈ ids`。
pub fn retain_visible<T>(rows: Vec<T>, pred: &RlsPredicate, id_of: impl Fn(&T) -> i64) -> Vec<T> {
    match pred {
        RlsPredicate::Unrestricted => rows,
        RlsPredicate::Empty => Vec::new(),
        RlsPredicate::In(ids) => {
            let set: HashSet<i64> = ids.iter().copied().collect();
            rows.into_iter()
                .filter(|row| set.contains(&id_of(row)))
                .collect()
        }
    }
}

// ── 判决执行参数 → 受控 SQL 谓词段（add-ngac-decision-params :: pep-typed-param-merge）──

/// 行级范围合取下推失败面（fail-closed）。
#[derive(Debug, thiserror::Error)]
pub enum RowScopePushdownError {
    /// 列名不在调用方白名单内（构造性注入防护；fail-closed）
    #[error("行级下推列 '{0}' 不在列白名单内——fail-closed（MUST NOT 静默放行）")]
    ColumnNotAllowed(String),
    /// Rhai 谓词合取不可下推（唯一文法红线：MUST NOT 翻译为 SQL；消费面 = 内存求值）
    #[error("RhaiPredicate 合取不可下推为 SQL（唯一文法红线）——消费面 = 内存求值")]
    RhaiNotPushdownable,
    /// 空显式集 = 恒零行（由调用方短路处理，构造器不产出谓词段）
    #[error("Ids(Some([])) 恒零行应由调用方短路（Empty 谓词），构造器不产出")]
    EmptyIdSet,
}

/// 受控 SQL 谓词段构造器：把 `RowScopeConjunct` 合取追加进 sqlx `QueryBuilder`。
///
/// 安全设计（注入面三重封堵，判据 = `tests/ngac_decision_params_test.rs` 对抗样本）：
/// 1. **列名**：必须 ∈ `allowed_columns`（调用方按资源注册表/表实况声明）且经
///    `quote_ident` 引用——未知名 fail-closed [`RowScopePushdownError::ColumnNotAllowed`]；
/// 2. **值**：全部经 `QueryBuilder::push_bind` 参数绑定——MUST NOT 以字面量拼接进 SQL；
/// 3. **文法**：`RhaiPredicate` 合取 MUST NOT 翻译为 SQL（唯一文法红线）——遇之即
///    [`RowScopePushdownError::RhaiNotPushdownable`]，消费面应先经内存求值（`params.rs`）。
///
/// 空合取集 = 不追加任何谓词（无约束）；`Ids(Some([]))` 恒零行由调用方按
/// [`RlsPredicate::Empty`] 短路（构造器拒绝产出——语义应显式而非藏进片段）。
pub fn append_row_scope_conditions(
    qb: &mut sqlx::QueryBuilder<sqlx::Postgres>,
    conjuncts: &[ngac_decision::params::RowScopeConjunct],
    allowed_columns: &[String],
    id_column: &str,
) -> Result<(), RowScopePushdownError> {
    let mut first = true;
    for conjunct in conjuncts {
        if !first {
            qb.push(" AND ");
        }
        match conjunct {
            ngac_decision::params::RowScopeConjunct::Ids { ids } => match ids {
                None => {
                    // 不限：不产出谓词（不消耗 AND 序位）
                    continue;
                }
                Some(list) => {
                    // 全量下推走 RlsPredicate::In 同款形态；恒零行短路见函数头注释
                    if list.is_empty() {
                        return Err(RowScopePushdownError::EmptyIdSet);
                    }
                    let col = quote_ident(allowed_columns, id_column)?;
                    qb.push(&col);
                    qb.push(" = ANY(");
                    qb.push_bind(list.clone());
                    qb.push(")");
                }
            },
            ngac_decision::params::RowScopeConjunct::Condition { field, op, value } => {
                let col = quote_ident(allowed_columns, field)?;
                qb.push(&col);
                qb.push(match op {
                    ngac_decision::params::ConditionOp::Eq => " = ",
                    ngac_decision::params::ConditionOp::Ne => " <> ",
                    ngac_decision::params::ConditionOp::In => " = ANY(",
                    ngac_decision::params::ConditionOp::Gt => " > ",
                    ngac_decision::params::ConditionOp::Gte => " >= ",
                    ngac_decision::params::ConditionOp::Lt => " < ",
                    ngac_decision::params::ConditionOp::Lte => " <= ",
                });
                qb.push_bind(value.clone());
                if matches!(op, ngac_decision::params::ConditionOp::In) {
                    qb.push(")");
                }
            }
            ngac_decision::params::RowScopeConjunct::RhaiPredicate { .. } => {
                return Err(RowScopePushdownError::RhaiNotPushdownable);
            }
        }
        first = false;
    }
    Ok(())
}

/// 白名单内列名引用（双引号 + 内部引号加倍；白名单外 fail-closed）。
fn quote_ident(allowed_columns: &[String], name: &str) -> Result<String, RowScopePushdownError> {
    if !allowed_columns.iter().any(|c| c == name) {
        return Err(RowScopePushdownError::ColumnNotAllowed(name.to_string()));
    }
    Ok(format!("\"{}\"", name.replace('"', "\"\"")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predicate_from_ids_covers_three_states() {
        assert_eq!(predicate_from_ids(None), RlsPredicate::Unrestricted);
        let empty: Vec<i64> = Vec::new();
        assert_eq!(
            predicate_from_ids(Some(&empty)),
            RlsPredicate::Empty,
            "显式空授权 = 恒零行（不得回落全量）"
        );
        assert_eq!(
            predicate_from_ids(Some(&vec![1, 2])),
            RlsPredicate::In(vec![1, 2])
        );
    }

    #[test]
    fn predicate_for_reads_only_named_type() {
        let mut ctx = RequestContext::new(1, "tester@example.com");
        ctx.set_visible_resource_ids("exchange_events", vec![5]);
        assert_eq!(
            predicate_for(Some(&ctx), "exchange_events"),
            RlsPredicate::In(vec![5])
        );
        assert_eq!(
            predicate_for(Some(&ctx), "exchange_places"),
            RlsPredicate::Unrestricted,
            "键缺失 = 无约束（逐类型独立）"
        );
        assert_eq!(
            predicate_for(None, "exchange_events"),
            RlsPredicate::Unrestricted
        );
    }

    #[test]
    fn retain_visible_three_states_and_order() {
        let rows = vec![(1_i64, "a"), (2, "b"), (3, "c")];
        assert_eq!(
            retain_visible(rows.clone(), &RlsPredicate::Unrestricted, |r| r.0),
            rows
        );
        assert!(retain_visible(rows.clone(), &RlsPredicate::Empty, |r| r.0).is_empty());
        assert_eq!(
            retain_visible(rows, &RlsPredicate::In(vec![3, 1, 99]), |r| r.0),
            vec![(1, "a"), (3, "c")],
            "保留可见 id 且保持输入相对序"
        );
    }
}
