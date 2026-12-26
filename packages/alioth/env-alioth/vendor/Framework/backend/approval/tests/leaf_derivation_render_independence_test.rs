//! 叶表名派生 MUST 与连接 `search_path` 无关（change: fix-leaf-derivation-render-dependence）
//!
//! 根因：`tableoid::regclass::text` 随会话渲染为 `zc_id_proc-approve` 或
//! `isahl."zc_id_proc-approve"` ⇒ `branch` / `context_leaf` 与白名单、前端字面量失配
//! （同 P6 缺陷族）。单连接池 + `SET search_path = public` 固化「无 isahl 前缀」会话状态。

use approval::models::ApprovalFlow;
use approval::repositories::ApprovalFlowRepository;
use common::data::ListQuery;
use crud::AliothRepository as _;

#[tokio::test]
async fn flow_branch_and_context_leaf_are_bare_under_public_search_path() {
    let pool = common::testing::connect_test_db_with_options(
        sqlx::postgres::PgPoolOptions::new().max_connections(1),
    )
    .await;
    sqlx::query("SET search_path = public")
        .execute(&pool)
        .await
        .expect("set search_path=public");

    // 自带夹具（环境自足）：断言依赖「库内有带 branch 的流程行」——空库/被清库
    // 上原为环境性假失败；插入一条 proc-approve 流程行消除该依赖（用后即清）。
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool.clone(), ("JC", "FTA", "↑_NA"))
            .await
            .expect("resolve dk");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_proc-approve"
           (id, notice, code, comments, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $1, 'leaf-derivation fixture', 1, $2, $3, $4)"#,
    )
    .bind("LEAF-DERIVATION-FIXTURE")
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(&pool)
    .await
    .expect("insert fixture flow");

    let repo = ApprovalFlowRepository::new(pool.clone());
    let page = repo
        .list(&ListQuery {
            page: 1,
            page_size: 50,
            filter_field: None,
            filter_op: None,
            filter_value: None,
            sort_field: None,
            sort_order: None,
            search: None,
        })
        .await
        .expect("list flows");

    let flows: Vec<&ApprovalFlow> = page.items.iter().filter(|f| f.branch.is_some()).collect();
    assert!(!flows.is_empty(), "测试库应有带 branch 的流程行");
    for f in flows {
        let branch = f.branch.as_deref().unwrap();
        assert!(
            !branch.contains("isahl") && !branch.contains('"'),
            "branch MUST 为裸叶表名（旧实现落 isahl.\"…\"）: {branch}"
        );
        assert!(branch.starts_with("zc_id_"), "branch 应为叶表名: {branch}");
    }

    // 单条口径：context_leaf 同族
    let one = repo
        .get(page.items[0].id)
        .await
        .expect("get flow")
        .expect("流程存在");
    assert!(
        !one.branch.as_deref().unwrap_or("").contains("isahl"),
        "get 的 branch 亦不得带 schema 限定"
    );
    if let Some(leaf) = one.context_leaf.as_deref() {
        assert!(
            !leaf.contains("isahl") && !leaf.contains('"'),
            "context_leaf MUST 为裸叶表名: {leaf}"
        );
    }

    // 夹具清理
    sqlx::query(r#"DELETE FROM isahl."zc_id_proc-approve" WHERE code = $1"#)
        .bind("LEAF-DERIVATION-FIXTURE")
        .execute(&pool)
        .await
        .expect("cleanup fixture flow");
}
