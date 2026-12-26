//! Integration tests for the leaf-write path (SchemaRepository, 原 ontology dispatcher 迁入)。

use ::common::testing::connect_test_db;
use crud::schema_repository::{AliothLeaf, Binding, SchemaRepository};

/// 夹具：`SchemaRepository` API 参数用表名 + 三条夹具语句同源（表名以 `$table:literal`
/// 出现一次，`concat!` 编译期固化；运行期无表名插值）。
macro_rules! biz_leaf_fixture {
    ($table:literal) => {
        /// 叶表名（`SchemaRepository` API 参数用值）。
        const TEST_BIZ_LEAF: &str = $table;
        /// 清场（按 notice）。
        const CLEAN_FIXTURE_ROWS_SQL: &str =
            concat!(r#"DELETE FROM isahl.""#, $table, r#"" WHERE notice = $1"#);
        /// 断言坐标三元组已写入。
        const LEAF_BINDING_SQL: &str = concat!(
            r#"SELECT dk_scene, dk_factor, dk_function FROM isahl.""#,
            $table,
            r#"" WHERE id = $1"#
        );
        /// 清场（按 id）。
        const DELETE_FIXTURE_ROW_SQL: &str =
            concat!(r#"DELETE FROM isahl.""#, $table, r#"" WHERE id = $1"#);
        /// 回读 notice（叶写路径 MUST 允许 notice，否则迁移会静默丢展示名）。
        const LEAF_NOTICE_SQL: &str = concat!(
            r#"SELECT notice FROM isahl.""#,
            $table,
            r#"" WHERE id = $1"#
        );
    };
}

biz_leaf_fixture!("zc_id_agre-pricing");

#[tokio::test]
async fn is_leaf_table_accepts_real_leaf() {
    let pool = connect_test_db().await;
    let d = SchemaRepository::new(pool);
    assert!(
        d.is_leaf_table(TEST_BIZ_LEAF).await.unwrap(),
        "{} should be a leaf",
        TEST_BIZ_LEAF
    );
}

#[tokio::test]
async fn is_leaf_table_rejects_internal_node() {
    let pool = connect_test_db().await;
    // 内部节点判定依赖继承视图。视图缺席时守卫退化为「表存在即放行」，本断言不适用。
    let (has_view,): (bool,) =
        sqlx::query_as("SELECT to_regclass('isahl.devv_inherits_view') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .expect("探测继承视图失败");
    if !has_view {
        return;
    }
    let d = SchemaRepository::new(pool);
    assert!(!d.is_leaf_table("zc_id_lifecycle").await.unwrap());
    assert!(!d.is_leaf_table("zc_id_storage").await.unwrap());
}

#[tokio::test]
async fn writable_columns_excludes_protected() {
    let pool = connect_test_db().await;
    let d = SchemaRepository::new(pool);
    let cols = d.writable_columns(TEST_BIZ_LEAF).await.unwrap();
    assert!(!cols.contains(&"id".to_string()));
    assert!(!cols.contains(&"created_at".to_string()));
    assert!(!cols.contains(&"deleted_at".to_string()));
    assert!(cols.contains(&"notice".to_string()) || cols.contains(&"code".to_string()));
}

#[tokio::test]
async fn create_in_leaf_persists_binding() {
    let pool = connect_test_db().await;
    let d = SchemaRepository::new(pool.clone());
    // Clean prior test data
    sqlx::query(CLEAN_FIXTURE_ROWS_SQL)
        .bind("__test_ontology_dispatcher__")
        .execute(&pool)
        .await
        .unwrap();

    let binding: Binding = (
        Some(111_111_111_111_111_111),
        Some(222_222_222_222_222_222),
        Some(333_333_333_333_333_333),
    );
    let leaf = AliothLeaf::new()
        .with("notice", "__test_ontology_dispatcher__")
        .with("code", "OD-001")
        .with("public", true);

    let new_id = d
        .create_in_leaf(TEST_BIZ_LEAF, binding, leaf, 1)
        .await
        .expect("create");
    assert!(new_id > 0);

    let row: (Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(LEAF_BINDING_SQL)
        .bind(new_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.0, Some(111_111_111_111_111_111));
    assert_eq!(row.1, Some(222_222_222_222_222_222));
    assert_eq!(row.2, Some(333_333_333_333_333_333));
    let notice: Option<String> = sqlx::query_scalar(LEAF_NOTICE_SQL)
        .bind(new_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(notice.as_deref(), Some("__test_ontology_dispatcher__"));

    sqlx::query(DELETE_FIXTURE_ROW_SQL)
        .bind(new_id)
        .execute(&pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn list_leaf_returns_paginated_rows() {
    let pool = connect_test_db().await;
    let d = SchemaRepository::new(pool);
    let rows = d.list_leaf(TEST_BIZ_LEAF, 1, 5).await.unwrap();
    assert!(rows.len() <= 5);
}

/// 继承视图缺席（极旧快照 / 骨架库）时，叶写判决 MUST 仍可判定：
/// 旧实现无条件查 `isahl_meta.meta_collections` ⇒ `relation does not exist` ⇒ 门户写径全体 400
/// （2026-11-25 批注 b00fe411「上传扫描件报错」根因）。
///
/// 本用例在平台库与 namespace 库两形态下都成立：视图在时按继承面判决；
/// 视图缺席时退化为「表存在即放行 / 不存在即拒」。
#[tokio::test]
async fn leaf_verdict_tolerates_absent_inheritance_view() {
    let pool = connect_test_db().await;
    let (has_view,): (bool,) =
        sqlx::query_as("SELECT to_regclass('isahl.devv_inherits_view') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .expect("探测继承视图失败");
    let d = SchemaRepository::new(pool);
    if has_view {
        assert!(
            !d.is_leaf_table("zc_id_lifecycle").await.unwrap(),
            "非叶内部节点 MUST 被拒"
        );
        assert!(
            d.is_leaf_table(TEST_BIZ_LEAF).await.unwrap(),
            "{} 仍为叶表",
            TEST_BIZ_LEAF
        );
        assert!(
            !d.is_leaf_table("zc_id_category").await.unwrap(),
            "有子表的表 MUST 被拒（无 carry 豁免）"
        );
    } else {
        assert!(
            d.is_leaf_table("zc_id_category").await.unwrap(),
            "视图缺席：表存在即放行"
        );
        assert!(
            !d.is_leaf_table("zc_id_no_such_table_for_leaf_test")
                .await
                .unwrap(),
            "视图缺席：不存在的表 MUST 判不可写"
        );
    }
}
