//! 行级 OA 软删契约测试（真实测试库 `aliothstudio_test`）。
//!
//! 契约来源：capability `entity-row-ngac-revocation`
//! （`entity-delete-soft-deletes-row-oa` / `row-oa-soft-delete-failure-is-reported` /
//! `row-oa-soft-delete-single-implementation`）；守门载体 `docs/specs/NGAC_SPEC.md` §2.2.1「删除链路」。
//!
//! 背景：`crud_delete` 与 `measurement` 三条自定义删除路径对 `isahl_auth.ngac_object_attribute`
//! 执行 `UPDATE … SET deleted_at = NOW(), deleted_by_id = $1 …`，而该表无 `deleted_by_id` 列
//! ⇒ 语句恒以 `42602` 失败且结果被 `let _ =` 丢弃 ⇒ 已删实体的 OA 永久残留活动态。
//!
//! 覆盖：
//! ① 软删生效：`deleted_at` 非空、审计列 `updated_by_id` 为操作人、返回 1 行
//! ② 幂等：重复软删返回 0 行且不改写既有 `deleted_at`
//! ③ 资源无活动 OA ⇒ 0 行（未注册 / 已软删）
//! ④ SQL 失败返回 `Err`（已关闭的连接池），不再静默
//! ⑤ 源码扫描：平台 `crud` 与 `measurement` 的 `src/` 下该语句恰好出现一次（单源）

use std::fs;
use std::path::{Path, PathBuf};

use common::testing::{connect_test_db, CleanupTarget, RunGuard};
use crud::soft_delete_resource_ngac;
use sqlx::PgPool;

/// NGAC 基础数据幂等预置：重置后的测试库无 policy_class，运行时 admin 初始化不覆盖测试库
/// （与 `approval/tests/common/mod.rs` 同一处置）。共享基础行，不随用例清理。
async fn ensure_default_policy_class(pool: &PgPool) -> i64 {
    if let Some(id) = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM isahl_auth.ngac_policy_class WHERE o_name = 'default' LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .expect("query policy class")
    {
        return id;
    }
    sqlx::query_scalar(
        r#"INSERT INTO isahl_auth.ngac_policy_class (o_name, description)
           VALUES ('default', '测试默认策略类') RETURNING id"#,
    )
    .fetch_one(pool)
    .await
    .expect("insert default policy class")
}

/// 操作人 MUST 是真实用户行：`ngac_object_attribute.updated_by_id` 有外键
/// `ngac_object_attribute_updated_by_id_fkey → auth_users(id)`（生产路径的操作人来自已认证请求）。
async fn ensure_test_user(pool: &PgPool, tag: &str) -> i64 {
    sqlx::query_scalar("INSERT INTO isahl_auth.auth_users (username) VALUES ($1) RETURNING id")
        .bind(format!("zz-row-oa-{tag}"))
        .fetch_one(pool)
        .await
        .expect("insert test user")
}

/// 插入一行带 run tag 的活动 OA（`fk_resource` 取合成 ZUID，避免与真实资源 id 撞车）。
async fn insert_oa(pool: &PgPool, o_name: &str, resource_type: &str) -> (i64, i64) {
    let class_id = ensure_default_policy_class(pool).await;
    let fk_resource: i64 = sqlx::query_scalar("SELECT isahl.gen_next_zuid()")
        .fetch_one(pool)
        .await
        .expect("synthetic resource id");
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl_auth.ngac_object_attribute
           (id, o_name, fk_policy_class, resource_type, fk_resource, created_at)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, NOW()) RETURNING id"#,
    )
    .bind(o_name)
    .bind(class_id)
    .bind(resource_type)
    .bind(fk_resource)
    .fetch_one(pool)
    .await
    .expect("insert oa");
    (id, fk_resource)
}

async fn oa_row(pool: &PgPool, id: i64) -> (Option<chrono::DateTime<chrono::Utc>>, Option<i64>) {
    sqlx::query_as::<_, (Option<chrono::DateTime<chrono::Utc>>, Option<i64>)>(
        "SELECT deleted_at, updated_by_id FROM isahl_auth.ngac_object_attribute WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("read oa")
}

/// 清理计划：先删 OA（其 `updated_by_id` 外键引用测试用户），再删测试用户。守卫在用例结束
/// （含 panic 展开）时自动执行，清理失败 fail-loud；夹具标识取 `guard.tag()`。
/// MUST 在任何夹具写入之前创建。
fn guard() -> RunGuard {
    RunGuard::from_plan(
        &["DELETE FROM isahl_auth.ngac_object_attribute WHERE o_name LIKE $1"],
        &[CleanupTarget::new("isahl_auth", "auth_users", "username")],
        &[],
    )
}

/// ① 软删生效：`deleted_at` 非空、`updated_by_id` 为操作人、返回 1 行。
#[tokio::test]
async fn soft_delete_marks_oa_deleted_with_audit_columns() {
    let pool = connect_test_db().await;
    let guard = guard();
    let tag = guard.tag().to_string();
    let user_id = ensure_test_user(&pool, &tag).await;
    let resource_type = format!("test-row-oa-{tag}");
    let (oa_id, fk_resource) =
        insert_oa(&pool, &format!("test-row-oa-{tag}-a"), &resource_type).await;
    assert_eq!(oa_row(&pool, oa_id).await.0, None, "前置：夹具为活动态");

    let affected = soft_delete_resource_ngac(&pool, user_id, &resource_type, fk_resource)
        .await
        .expect("soft delete");

    assert_eq!(affected, 1);
    let (deleted_at, updated_by) = oa_row(&pool, oa_id).await;
    assert!(
        deleted_at.is_some(),
        "OA MUST 被软删（deleted_at IS NOT NULL）"
    );
    assert_eq!(
        updated_by,
        Some(user_id),
        "审计列 updated_by_id MUST 为执行删除的用户"
    );
    // 清理（OA → 测试用户）由 guard 在作用域结束时执行
}

/// ② + ③ 幂等：重复软删返回 0 行且不改写既有 `deleted_at`；资源无活动 OA ⇒ 0 行。
#[tokio::test]
async fn soft_delete_is_idempotent_and_noop_without_active_oa() {
    let pool = connect_test_db().await;
    let guard = guard();
    let tag = guard.tag().to_string();
    let user_id = ensure_test_user(&pool, &tag).await;
    let resource_type = format!("test-row-oa-{tag}");
    let (oa_id, fk_resource) =
        insert_oa(&pool, &format!("test-row-oa-{tag}-a"), &resource_type).await;

    assert_eq!(
        soft_delete_resource_ngac(&pool, user_id, &resource_type, fk_resource)
            .await
            .expect("first"),
        1
    );
    let first_deleted_at = oa_row(&pool, oa_id).await.0;

    assert_eq!(
        soft_delete_resource_ngac(&pool, user_id, &resource_type, fk_resource)
            .await
            .expect("second"),
        0,
        "已软删的 OA MUST NOT 被再次命中"
    );
    let (again_deleted_at, again_updated_by) = oa_row(&pool, oa_id).await;
    assert_eq!(
        again_deleted_at, first_deleted_at,
        "重复软删 MUST NOT 改写 deleted_at"
    );
    assert_eq!(
        again_updated_by,
        Some(user_id),
        "重复软删 MUST NOT 改写审计列"
    );

    // 资源本无 OA（未注册）⇒ 0 行，不是错误
    let orphan: i64 = sqlx::query_scalar("SELECT isahl.gen_next_zuid()")
        .fetch_one(&pool)
        .await
        .expect("synthetic id");
    assert_eq!(
        soft_delete_resource_ngac(&pool, user_id, &resource_type, orphan)
            .await
            .expect("noop"),
        0
    );
    // 清理（OA → 测试用户）由 guard 在作用域结束时执行
}

/// ④ SQL 失败返回 `Err` 而非静默（此前 `let _ =` 吞掉了列不存在的 `42602`）。
#[tokio::test]
async fn sql_failure_returns_err_instead_of_silent_ok() {
    let pool = connect_test_db().await;
    pool.close().await;
    let res = soft_delete_resource_ngac(&pool, 1, "test-row-oa-closed", 1).await;
    assert!(
        matches!(res, Err(sqlx::Error::PoolClosed)),
        "连接不可用 MUST 返回 Err（调用点据此留痕），实际 {res:?}"
    );
}

/// ⑤ 源码扫描：平台 `crud` 与 `measurement` 的 `src/` 下，行级 OA 软删语句恰好出现一次。
///
/// 源码字面量以 `\` 续行跨行书写 ⇒ 比较前删除全部空白与续行符。修复前为 4 处
/// （`crud/handler.rs` 1 + `measurement` 3），本用例必红。
#[tokio::test]
async fn soft_delete_statement_has_single_implementation() {
    fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                rs_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace dir");
    let mut files = Vec::new();
    for crate_name in ["crud", "measurement"] {
        rs_files(&backend.join(crate_name).join("src"), &mut files);
    }
    assert!(
        files.len() > 2,
        "源码扫描面为空：{:?}（夹具定位失败 ⇒ 判据失效）",
        backend
    );

    let needle = "UPDATEisahl_auth.ngac_object_attributeSETdeleted_at=NOW()";
    let mut hits: Vec<PathBuf> = Vec::new();
    for file in &files {
        let src = fs::read_to_string(file).expect("read source");
        let flat: String = src
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '\\')
            .collect();
        if flat.contains(needle) {
            hits.push(file.clone());
        }
    }

    assert_eq!(
        hits.len(),
        1,
        "行级 OA 软删语句 MUST 只有一处实现（crud::handler::soft_delete_resource_ngac），实际出现在：{hits:?}"
    );
    assert!(
        hits[0].ends_with(Path::new("crud").join("src").join("handler.rs")),
        "单源 MUST 落在 crud/src/handler.rs：{:?}",
        hits[0]
    );
}
