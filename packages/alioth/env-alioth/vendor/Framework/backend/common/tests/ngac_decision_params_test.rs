//! 判决执行参数消费面判据（add-ngac-decision-params :: pep-typed-param-merge /
//! row-scope-dual-carrier）：
//! - 受控 SQL 谓词段构造器：值全参数绑定 / 列白名单 fail-closed / Rhai 拒下推 /
//!   Ids 三态承载 / 多合取 AND
//! - Rhai 谓词内存求值对接：fail-closed（未注入求值器 ⇒ 拒）
//!
//! 运行：cargo test -p common --test ngac_decision_params_test

use common::visibility::{append_row_scope_conditions, RowScopePushdownError};
use ngac_decision::params::{ConditionOp, DecisionParams, RowScopeConjunct};
use sqlx::QueryBuilder;

fn allowed() -> Vec<String> {
    vec![
        "id".to_string(),
        "tenant_id".to_string(),
        "amount".to_string(),
    ]
}

fn build_sql(
    conjuncts: &[RowScopeConjunct],
    allowed: &[String],
) -> Result<String, RowScopePushdownError> {
    let mut qb: QueryBuilder<sqlx::Postgres> = QueryBuilder::new("SELECT 1 FROM t WHERE ");
    append_row_scope_conditions(&mut qb, conjuncts, allowed, "id")?;
    Ok(qb.sql().as_str().to_string())
}

#[test]
fn condition_binds_value_never_interpolates() {
    let conjuncts = vec![RowScopeConjunct::Condition {
        field: "tenant_id".into(),
        op: ConditionOp::Eq,
        value: serde_json::json!("pwn'-- ; DROP TABLE x"),
    }];
    let sql = build_sql(&conjuncts, &allowed()).unwrap();
    assert_eq!(
        sql, r#"SELECT 1 FROM t WHERE "tenant_id" = $1"#,
        "值 MUST 走占位绑定（注入面零内联）"
    );
    assert!(
        !sql.contains("pwn"),
        "值文本 MUST NOT 内联进 SQL（注入面封堵）"
    );
    assert!(!sql.contains("DROP"), "值文本 MUST NOT 内联进 SQL");
}

#[test]
fn unknown_column_fails_closed() {
    let conjuncts = vec![RowScopeConjunct::Condition {
        field: "1=1; DROP TABLE x".into(),
        op: ConditionOp::Eq,
        value: serde_json::json!(1),
    }];
    let err = build_sql(&conjuncts, &allowed()).unwrap_err();
    assert!(matches!(err, RowScopePushdownError::ColumnNotAllowed(_)));
    let conjuncts2 = vec![RowScopeConjunct::Condition {
        field: "secret_col".into(),
        op: ConditionOp::Eq,
        value: serde_json::json!(1),
    }];
    assert!(matches!(
        build_sql(&conjuncts2, &allowed()).unwrap_err(),
        RowScopePushdownError::ColumnNotAllowed(_)
    ));
}

#[test]
fn rhai_predicate_is_never_translated_to_sql() {
    let conjuncts = vec![RowScopeConjunct::RhaiPredicate {
        expr: "user_id == created_by".into(),
    }];
    assert!(
        matches!(
            build_sql(&conjuncts, &allowed()).unwrap_err(),
            RowScopePushdownError::RhaiNotPushdownable
        ),
        "唯一文法红线：Rhai 谓词 MUST NOT 翻译 SQL"
    );
}

#[test]
fn ids_dual_form_and_empty_short_circuit() {
    // Ids(None) = 不限 ⇒ 不产出谓词段
    let sql = build_sql(&[RowScopeConjunct::Ids { ids: None }], &allowed()).unwrap();
    assert_eq!(sql, "SELECT 1 FROM t WHERE ");
    // Ids(Some) = id = ANY(绑定)
    let sql = build_sql(
        &[RowScopeConjunct::Ids {
            ids: Some(vec![7, 8]),
        }],
        &allowed(),
    )
    .unwrap();
    assert!(sql.contains(r#""id" = ANY("#), "显式集下推 ANY 形态: {sql}");
    // Ids(Some([])) = 恒零行 ⇒ 构造器拒绝（调用方按 Empty 短路）
    assert!(matches!(
        build_sql(&[RowScopeConjunct::Ids { ids: Some(vec![]) }], &allowed()).unwrap_err(),
        RowScopePushdownError::EmptyIdSet
    ));
}

#[test]
fn multiple_conjuncts_join_with_and() {
    let conjuncts = vec![
        RowScopeConjunct::Condition {
            field: "tenant_id".into(),
            op: ConditionOp::Eq,
            value: serde_json::json!(5),
        },
        RowScopeConjunct::Condition {
            field: "amount".into(),
            op: ConditionOp::Gte,
            value: serde_json::json!(100),
        },
    ];
    let sql = build_sql(&conjuncts, &allowed()).unwrap();
    assert_eq!(
        sql, r#"SELECT 1 FROM t WHERE "tenant_id" = $1 AND "amount" >= $2"#,
        "多源行级 = AND 合一（合取语义，值全占位绑定）"
    );
    assert_eq!(sql.matches(" AND ").count(), 1);
}

#[tokio::test]
async fn rhai_conjuncts_fail_closed_without_evaluator() {
    // 未注入求值器 ⇒ fail-closed（MUST NOT 放行）
    let ctx = ngac_decision::ConditionContext::default();
    let params = DecisionParams {
        row_scope: vec![RowScopeConjunct::RhaiPredicate {
            expr: "true".into(),
        }],
        field_scope: None,
    };
    assert!(
        !params.rhai_conjuncts_allow(&ctx),
        "rhai_eval 缺失 ⇒ 拒（fail-closed）"
    );
}
