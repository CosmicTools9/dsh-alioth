//! 级联软删除集成测试（真实测试库，isahl schema 已 seed）。
//!
//! 覆盖：关系表级联 / 子实体递归级联 / 业务引用默认不级联+显式开启 /
//! 批量级联 / 单事务原子性（级联失败整体回滚）。
//! 每用例插入的行与临时触发器在用例内清理（触发器名带 nanos 后缀防重名；
//! 破坏触发器另带**行级守卫**防并行用例串扰——表级触发器共享作用面，见
//! `cascade_rolls_back_on_target_failure` 内注释）。

use common::sql_dispatch::{DynamicSql, Ident, SqlPart};
use common::testing::connect_test_db;
use crud::entity::Identifiable;
use crud::query_builder::QueryBuilder;
use crud::AliothDbEntity;
use sqlx::{PgPool, Row};

// ─────────────────────────────────────────────────────────────────────────────
// 测试实体（复用真实表结构的最小 AliothDbEntity）
// ─────────────────────────────────────────────────────────────────────────────

#[derive(sqlx::FromRow, serde::Serialize, Clone)]
struct StatusEntity {
    id: i64,
}
impl Identifiable for StatusEntity {
    fn id(&self) -> i64 {
        self.id
    }
}
impl AliothDbEntity for StatusEntity {
    fn table_name() -> &'static str {
        r#""isahl"."zc_id_status""#
    }
    const SELECT_FIELDS: &'static str = "id";
    const ENTITY_NAME: &'static str = "test-status";
    const SOFT_DELETE: bool = true;
    const HAS_AUDIT: bool = false;
}

#[derive(sqlx::FromRow, serde::Serialize, Clone)]
struct SubjectsEntity {
    id: i64,
}
impl Identifiable for SubjectsEntity {
    fn id(&self) -> i64 {
        self.id
    }
}
impl AliothDbEntity for SubjectsEntity {
    fn table_name() -> &'static str {
        r#""isahl"."zc_id_subjects""#
    }
    const SELECT_FIELDS: &'static str = "id";
    const ENTITY_NAME: &'static str = "test-subjects";
    const SOFT_DELETE: bool = true;
    const HAS_AUDIT: bool = false;
}

#[derive(sqlx::FromRow, serde::Serialize, Clone)]
struct VersionEntity {
    id: i64,
}
impl Identifiable for VersionEntity {
    fn id(&self) -> i64 {
        self.id
    }
}
impl AliothDbEntity for VersionEntity {
    fn table_name() -> &'static str {
        r#""isahl"."zc_id_version""#
    }
    const SELECT_FIELDS: &'static str = "id";
    const ENTITY_NAME: &'static str = "test-version";
    const SOFT_DELETE: bool = true;
    const HAS_AUDIT: bool = false;
}

// ─────────────────────────────────────────────────────────────────────────────
// 数据助手
// ─────────────────────────────────────────────────────────────────────────────

fn tag() -> String {
    format!(
        "cascade-test-{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

/// 夹具语句的静态 SQL 注册表：表名以 `$table:literal` 传入，`concat!` 编译期固化
/// （无运行期拼串、无 `AssertSqlSafe`）。
macro_rules! fixture_sqls {
    ($prefix:literal, $suffix:literal, [$($table:literal),+ $(,)?]) => {
        &[$(($table, concat!($prefix, $table, $suffix))),+]
    };
}

/// 插入夹具行：表集 = 本文件 `insert_row` 的全部调用点。
///
/// **叶表路线**（`.leaf-insert-baseline.txt` 2026-10-14 登记条目的退出路径②，2026-10-24 清偿）：
/// INSERT 一律落**真叶表**（`isahl.gf_query_leafs` 判定），键仍按父表逻辑名登记——
/// `soft_delete` / `deleted_at_of` / `hard_delete` 均经**父表**继承可见性触达叶行
/// （UPDATE/SELECT/DELETE 父表默认扫子树），断言语义与直插父表逐字相同。
/// 叶表演进史：基线登记时的 `zc_id_tick-pickup` 等叶已随模型演进消失，现叶经
/// gf_query_leafs 重核（2026-10-24，dev/test 两库同集）。
///
/// 三列含义：父表逻辑名 / 叶表 INSERT SQL / 是否需坐标三元组。坐标契约（§6.12 声明即必须；
/// §4.3.3 `dk_function` 为类派生源）：lifecycle 子树（含 subjects/version 子树）叶表 INSERT
/// MUST 带 `dk_scene/dk_factor/dk_function`，值经 `ontology_binding::resolve` 解析（禁硬编码
/// ZUID）；`zc_id_stus-approve` 不挂坐标列（status 子树无坐标契约），但其 `flag` 是
/// `isahl.status_flag` 枚举、**非空且无默认值**（模型侧 `CONSTRAINT
/// zc_id_status_flag_not_null`）⇒ 只给 `notice` 会 `23502`（2026-10-14 实测）。
/// 模型给叶表新增非空列时，此处 MUST 同步（保持编译期固化、无运行期拼串）。
const INSERT_ROW_SQL: &[(&str, &str, bool)] = &[
    // 叶 = zc_id_appr-authorization（zc_id_lifecycle 真叶）
    (
        "zc_id_lifecycle",
        r#"INSERT INTO isahl."zc_id_appr-authorization" (notice, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4) RETURNING id"#,
        true,
    ),
    // 叶 = zc_id_stus-approve（zc_id_status 真叶）；flag 取枚举中位态 `doing`
    // ——本文件断言只关心行存在与软删级联，与阶段语义无关
    (
        "zc_id_status",
        r#"INSERT INTO isahl."zc_id_stus-approve" (notice, flag) VALUES ($1, 'doing') RETURNING id"#,
        false,
    ),
    // 叶 = zc_id_subj-supranational（zc_id_subjects 真叶；基线登记时的点名叶，仍存活）
    (
        "zc_id_subjects",
        r#"INSERT INTO isahl."zc_id_subj-supranational" (notice, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4) RETURNING id"#,
        true,
    ),
    // 叶 = zc_id_bill-check（zc_id_version 真叶）
    (
        "zc_id_version",
        r#"INSERT INTO isahl."zc_id_bill-check" (notice, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4) RETURNING id"#,
        true,
    ),
];

/// 夹具坐标码（值经 `ontology_binding::resolve` 解析 code→ZUID）：与 appr-payment 夹具同码
/// ——该码三元组在本文件已被 lifecycle 叶表实测可解析；断言与坐标语义无关，三叶表共用。
const FIXTURE_COORDS: (&str, &str, &str) = ("JC", "FTA", "↑_NA");

/// 软删断言探针：表集 = 本文件 `deleted_at_of` 的全部调用点。
const DELETED_AT_SQL: &[(&str, &str)] = fixture_sqls!(
    r#"SELECT deleted_at FROM isahl.""#,
    r#"" WHERE id = $1"#,
    [
        "zc_id_appr-payment",
        "zc_id_deta-alert",
        "zc_id_lifecycle",
        "zc_id_lifecycle_r_primary-status",
        "zc_id_lifecycle_r_status",
        "zc_id_status",
        "zc_id_version",
    ]
);

/// 用例内清理（物理删除）：表集 = 本文件 `hard_delete` 的全部调用点。
const HARD_DELETE_SQL: &[(&str, &str)] = fixture_sqls!(
    r#"DELETE FROM isahl.""#,
    r#"" WHERE id = $1"#,
    [
        "zc_id_appr-payment",
        "zc_id_deta-alert",
        "zc_id_lifecycle",
        "zc_id_lifecycle_r_primary-status",
        "zc_id_lifecycle_r_status",
        "zc_id_status",
        "zc_id_subjects",
        "zc_id_version",
    ]
);

/// 夹具表名 → 编译期静态 SQL（未登记表名 fail-visible，不回落拼串）。
fn fixture_sql(registry: &[(&'static str, &'static str)], table: &str) -> &'static str {
    registry
        .iter()
        .find(|(t, _)| *t == table)
        .map(|(_, sql)| *sql)
        .unwrap_or_else(|| panic!("未登记夹具表名: {table}"))
}

async fn insert_row(pool: &PgPool, table: &str, notice: &str) -> i64 {
    let (sql, needs_coords) = INSERT_ROW_SQL
        .iter()
        .find(|(t, _, _)| *t == table)
        .map(|(_, s, c)| (*s, *c))
        .unwrap_or_else(|| panic!("未登记夹具表名: {table}"));
    if needs_coords {
        let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, FIXTURE_COORDS)
            .await
            .expect("resolve fixture coords");
        sqlx::query(sql)
            .bind(notice)
            .bind(dk_scene)
            .bind(dk_factor)
            .bind(dk_function)
            .fetch_one(pool)
            .await
            .expect("insert row")
            .get::<i64, _>("id")
    } else {
        sqlx::query(sql)
            .bind(notice)
            .fetch_one(pool)
            .await
            .expect("insert row")
            .get::<i64, _>("id")
    }
}

/// 插入 r_primary-status 桥接行（ref_left → lifecycle，ref_right → status）
async fn insert_relation_row(pool: &PgPool, notice: &str, ref_left: i64, ref_right: i64) -> i64 {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status" (notice, ref_left, ref_right)
           VALUES ($1, $2, $3) RETURNING id"#,
    )
    .bind(notice)
    .bind(ref_left)
    .bind(ref_right)
    .fetch_one(pool)
    .await
    .expect("insert relation row")
    .get::<i64, _>("id")
}

/// 插入明细业务引用行（deta-alert.fk_biller → zc_id_subjects）
async fn insert_biz_ref_row(pool: &PgPool, notice: &str, fk_biller: i64) -> i64 {
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID。
    // 锚定对重锚（2026-11-10）：原 zc_id_deta-tsp 已退役（模型收拢，三方实测无表）——
    // 现行 detail 对 = deta-alert.fk_biller → zc_id_subjects（detail 族前缀判定不变）。
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, FIXTURE_COORDS)
        .await
        .expect("resolve zc_id_deta-alert coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_deta-alert" (notice, fk_biller, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5) RETURNING id"#,
    )
    .bind(notice)
    .bind(fk_biller)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .expect("insert biz ref row")
    .get::<i64, _>("id")
}

/// 插入 version 层级行（可选 fk_previous 指向父行）
async fn insert_manu_row(pool: &PgPool, notice: &str, fk_previous: Option<i64>) -> i64 {
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "GEB", "↑_DA"))
        .await
        .expect("resolve dk coords");
    match fk_previous {
        Some(parent) => sqlx::query(
            r#"INSERT INTO isahl."zc_id_prod-prj_vcs_file-made"
               (notice, fk_previous, dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, $4, $5) RETURNING id"#,
        )
        .bind(notice)
        .bind(parent)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .fetch_one(pool)
        .await
        .expect("insert manu row")
        .get::<i64, _>("id"),
        None => insert_row(pool, "zc_id_version", notice).await,
    }
}

async fn deleted_at_of(
    pool: &PgPool,
    table: &str,
    id: i64,
) -> Option<chrono::DateTime<chrono::Utc>> {
    sqlx::query(fixture_sql(DELETED_AT_SQL, table))
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("query deleted_at")
        .and_then(|r| {
            r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("deleted_at")
                .ok()
                .flatten()
        })
}

async fn hard_delete(pool: &PgPool, table: &str, id: i64) {
    sqlx::query(fixture_sql(HARD_DELETE_SQL, table))
        .bind(id)
        .execute(pool)
        .await
        .expect("hard delete cleanup");
}

/// status + r_primary-status 桥接行（ref_right → status）
async fn seed_status_relation(pool: &PgPool, notice: &str) -> (i64, i64, i64) {
    let status_id = insert_row(pool, "zc_id_status", notice).await;
    let lc_id = insert_row(pool, "zc_id_lifecycle", notice).await;
    let rel_id = insert_relation_row(pool, notice, lc_id, status_id).await;
    (status_id, lc_id, rel_id)
}

/// lifecycle + deta-trade-order 业务引用行（fk_list → lifecycle）
async fn seed_biz_ref(pool: &PgPool, notice: &str) -> (i64, i64) {
    let subject_id = insert_row(pool, "zc_id_subjects", notice).await;
    // 现存真实标量业务引用（fk_index 生成数据）：zc_id_deta-alert.fk_biller → zc_id_subjects
    // （锚定对重锚 2026-11-10：原 deta-tsp.fk_item → lifecycle 已随表退役）
    let order_id = insert_biz_ref_row(pool, notice, subject_id).await;
    (subject_id, order_id)
}

/// 清理上次异常中断可能残留的同名前缀测试触发器（自愈，防跨 run 污染）。
async fn cleanup_leaked_fail_triggers(pool: &PgPool) {
    let leftover: Vec<String> = sqlx::query(
        "SELECT tgname FROM pg_trigger WHERE NOT tgisinternal AND tgname LIKE 'tg_cascade_fail_%'",
    )
    .fetch_all(pool)
    .await
    .expect("list leftover triggers")
    .into_iter()
    .map(|r| r.get::<String, _>("tgname"))
    .collect();
    for t in leftover {
        let sql = DynamicSql::build(
            "DROP TRIGGER IF EXISTS {} ON isahl.\"zc_id_lifecycle_r_primary-status\"",
            &[SqlPart::Ident(Ident::parse(&t).expect("trigger name"))],
        )
        .expect("assemble drop leftover trigger sql");
        ::common::testing::cleanup_exec_safe(pool, sql.sql_safe())
            .await
            .expect("drop leftover trigger");
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 3.1 关系表级联（REQ-NFR-005 验收(1)：JOIN 可见关联数据 deleted_at 均置位）
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn relation_cascade_on_soft_delete() {
    let pool = connect_test_db().await;
    cleanup_leaked_fail_triggers(&pool).await;
    let notice = tag();
    let (status_id, lc_id, rel_id) = seed_status_relation(&pool, &notice).await;

    let rows = QueryBuilder::<StatusEntity>::soft_delete(&pool, status_id, 1)
        .await
        .expect("soft delete status");
    assert_eq!(rows, 1);

    assert!(
        deleted_at_of(&pool, "zc_id_lifecycle_r_primary-status", rel_id)
            .await
            .is_some(),
        "关系表行应随主删除同事务置位 deleted_at"
    );
    // 非级联目标（生命周期行本身）不受影响
    assert!(
        deleted_at_of(&pool, "zc_id_lifecycle", lc_id)
            .await
            .is_none(),
        "无关行 deleted_at 不得置位"
    );

    hard_delete(&pool, "zc_id_lifecycle_r_primary-status", rel_id).await;
    hard_delete(&pool, "zc_id_lifecycle", lc_id).await;
    hard_delete(&pool, "zc_id_status", status_id).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// 3.3 业务引用级联：非明细默认不级联；明细（detail 族）默认级联（用户裁决）
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn detail_business_ref_cascades_by_default() {
    let pool = connect_test_db().await;
    let notice = tag();
    let (lc_id, order_id) = seed_biz_ref(&pool, &notice).await;

    // 默认配置（detail_business_refs=true）：明细随主实体软删级联
    QueryBuilder::<SubjectsEntity>::soft_delete(&pool, lc_id, 1)
        .await
        .expect("soft delete subjects");

    assert!(
        deleted_at_of(&pool, "zc_id_deta-alert", order_id)
            .await
            .is_some(),
        "明细（zc_id_deta-alert）引用默认应级联（2026-08-27 用户裁决）"
    );

    hard_delete(&pool, "zc_id_deta-alert", order_id).await;
    hard_delete(&pool, "zc_id_subjects", lc_id).await;
}

#[tokio::test]
async fn non_detail_business_ref_not_cascaded_by_default() {
    let pool = connect_test_db().await;
    let notice = tag();
    // 非明细业务引用：zc_id_appr-payment.fk_subject → zc_id_subjects
    let subject_id = insert_row(&pool, "zc_id_subjects", &notice).await;
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("JC", "FTA", "↑_NA"))
            .await
            .expect("resolve zc_id_appr-payment coords");
    let payment_id: i64 = sqlx::query(
        r#"INSERT INTO isahl."zc_id_appr-payment" (notice, fk_subject, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5) RETURNING id"#,
    )
    .bind(notice)
    .bind(subject_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(&pool)
    .await
    .expect("insert appr-payment row")
    .get::<i64, _>("id");

    QueryBuilder::<SubjectsEntity>::soft_delete(&pool, subject_id, 1)
        .await
        .expect("soft delete subjects");

    assert!(
        deleted_at_of(&pool, "zc_id_appr-payment", payment_id)
            .await
            .is_none(),
        "非明细业务引用默认不得级联"
    );

    hard_delete(&pool, "zc_id_appr-payment", payment_id).await;
    hard_delete(&pool, "zc_id_subjects", subject_id).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// 3.2 子实体递归级联（父 → 子 → 孙，fk_previous 链）
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn child_entity_cascade_recursive() {
    let pool = connect_test_db().await;
    let notice = tag();

    let parent = insert_manu_row(&pool, &notice, None).await;
    let child = insert_manu_row(&pool, &notice, Some(parent)).await;
    let grandchild = insert_manu_row(&pool, &notice, Some(child)).await;

    QueryBuilder::<VersionEntity>::soft_delete(&pool, parent, 1)
        .await
        .expect("soft delete parent");

    assert!(
        deleted_at_of(&pool, "zc_id_version", child).await.is_some(),
        "子行应随父删除级联"
    );
    assert!(
        deleted_at_of(&pool, "zc_id_version", grandchild)
            .await
            .is_some(),
        "孙行应递归级联"
    );

    hard_delete(&pool, "zc_id_version", parent).await;
    hard_delete(&pool, "zc_id_version", child).await;
    hard_delete(&pool, "zc_id_version", grandchild).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// 3.4 批量删除级联
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn batch_soft_delete_cascades_relation_rows() {
    let pool = connect_test_db().await;
    cleanup_leaked_fail_triggers(&pool).await;
    let notice = tag();

    let (s1, lc1, r1) = seed_status_relation(&pool, &format!("{}-a", notice)).await;
    let (s2, lc2, r2) = seed_status_relation(&pool, &format!("{}-b", notice)).await;

    let rows = QueryBuilder::<StatusEntity>::batch_soft_delete(&pool, &[s1, s2], 1)
        .await
        .expect("batch soft delete");
    assert_eq!(rows, 2);

    assert!(
        deleted_at_of(&pool, "zc_id_lifecycle_r_primary-status", r1)
            .await
            .is_some(),
        "batch 级联：第一条 status 的关联行应置位"
    );
    assert!(
        deleted_at_of(&pool, "zc_id_lifecycle_r_primary-status", r2)
            .await
            .is_some(),
        "batch 级联：第二条 status 的关联行应置位"
    );

    hard_delete(&pool, "zc_id_lifecycle_r_primary-status", r1).await;
    hard_delete(&pool, "zc_id_lifecycle", lc1).await;
    hard_delete(&pool, "zc_id_status", s1).await;
    hard_delete(&pool, "zc_id_lifecycle_r_primary-status", r2).await;
    hard_delete(&pool, "zc_id_lifecycle", lc2).await;
    hard_delete(&pool, "zc_id_status", s2).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// 3.4 单事务原子性：级联目标 UPDATE 失败 → 主实体一并回滚
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn cascade_rolls_back_on_target_failure() {
    let pool = connect_test_db().await;
    let notice = tag();
    let (status_id, lc_id, rel_id) = seed_status_relation(&pool, &notice).await;

    // 自愈：清理上次异常中断可能残留的同名前缀触发器
    cleanup_leaked_fail_triggers(&pool).await;

    // 在关系表上安装 BEFORE UPDATE 触发器，令**本用例目标行**的级联 UPDATE 必然失败。
    // 行级守卫（IF NEW.id = rel_id）：触发器是表级的，并行用例共享该表——无守卫时本用例的
    // 破坏触发器会拦截其他用例的级联 UPDATE（2026-10-24 实测：HEAD 并行 3/3 必现两例失败，
    // 与夹具内容无关）；nanos 后缀只防重名，不防串扰。
    let fn_name = format!(
        "tf_cascade_fail_{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    let tg_name = format!("tg_cascade_fail_{}", fn_name);
    let create_fn = DynamicSql::build(
        "CREATE OR REPLACE FUNCTION isahl.{}() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               IF NEW.id = ({}) THEN RAISE EXCEPTION 'cascade rollback test'; END IF;
               RETURN NEW;
             END $$",
        &[
            SqlPart::Ident(Ident::parse(&fn_name).expect("fn name")),
            SqlPart::Number(rel_id),
        ],
    )
    .expect("assemble fail function sql");
    sqlx::query(create_fn.sql_safe())
        .execute(&pool)
        .await
        .expect("create fail function");
    let create_tg = DynamicSql::build(
        "CREATE TRIGGER {} BEFORE UPDATE ON isahl.\"zc_id_lifecycle_r_primary-status\" FOR EACH ROW EXECUTE FUNCTION isahl.{}()",
        &[
            SqlPart::Ident(Ident::parse(&tg_name).expect("tg name")),
            SqlPart::Ident(Ident::parse(&fn_name).expect("fn name")),
        ],
    )
    .expect("assemble fail trigger sql");
    sqlx::query(create_tg.sql_safe())
        .execute(&pool)
        .await
        .expect("create fail trigger");

    // 级联目标 UPDATE 失败 → 整体回滚（主实体 deleted_at 不得置位）
    let result = QueryBuilder::<StatusEntity>::soft_delete(&pool, status_id, 1).await;
    assert!(result.is_err(), "级联失败应返回错误");

    assert!(
        deleted_at_of(&pool, "zc_id_status", status_id)
            .await
            .is_none(),
        "级联失败时主实体必须回滚（无部分级联残留）"
    );
    assert!(
        deleted_at_of(&pool, "zc_id_lifecycle_r_primary-status", rel_id)
            .await
            .is_none(),
        "级联失败时关联行不得置位"
    );

    // 清理触发器 + 数据
    let drop_tg = DynamicSql::build(
        "DROP TRIGGER {} ON isahl.\"zc_id_lifecycle_r_primary-status\"",
        &[SqlPart::Ident(Ident::parse(&tg_name).expect("tg name"))],
    )
    .expect("assemble drop fail trigger sql");
    sqlx::query(drop_tg.sql_safe())
        .execute(&pool)
        .await
        .expect("drop fail trigger");
    let drop_fn = DynamicSql::build(
        "DROP FUNCTION isahl.{}()",
        &[SqlPart::Ident(Ident::parse(&fn_name).expect("fn name"))],
    )
    .expect("assemble drop fail function sql");
    sqlx::query(drop_fn.sql_safe())
        .execute(&pool)
        .await
        .expect("drop fail function");
    hard_delete(&pool, "zc_id_lifecycle_r_primary-status", rel_id).await;
    hard_delete(&pool, "zc_id_lifecycle", lc_id).await;
    hard_delete(&pool, "zc_id_status", status_id).await;
}

/// 行作用域实体的批量软删：**域外 id 不参与级联**（主表行未被软删 ⇒ 子行/桥行 MUST 原样）。
#[derive(sqlx::FromRow, serde::Serialize, Clone)]
struct ScopedStatusEntity {
    id: i64,
}
impl Identifiable for ScopedStatusEntity {
    fn id(&self) -> i64 {
        self.id
    }
}
impl AliothDbEntity for ScopedStatusEntity {
    fn table_name() -> &'static str {
        r#""isahl"."zc_id_status""#
    }
    const SELECT_FIELDS: &'static str = "id";
    const ENTITY_NAME: &'static str = "test-scoped-status";
    const SOFT_DELETE: bool = true;
    const HAS_AUDIT: bool = false;
    const ROW_FILTER: &'static str = "(notice IS NULL OR notice NOT LIKE 'x-%')";
}

#[tokio::test]
async fn batch_soft_delete_cascades_only_affected_ids() {
    let pool = connect_test_db().await;
    let tag = tag();
    let (outside_status, outside_lc, outside_rel) =
        seed_status_relation(&pool, &format!("x-{tag}-domain-outside")).await;
    let (inside_status, inside_lc, inside_rel) =
        seed_status_relation(&pool, &format!("{tag}-domain-inside")).await;

    let rows = QueryBuilder::<ScopedStatusEntity>::batch_soft_delete(
        &pool,
        &[outside_status, inside_status],
        1,
    )
    .await
    .expect("batch soft delete");
    assert_eq!(rows, 1, "仅域内 status 被软删");

    assert!(
        deleted_at_of(&pool, "zc_id_status", outside_status)
            .await
            .is_none(),
        "域外主行 MUST 保持未删"
    );
    assert!(
        deleted_at_of(&pool, "zc_id_lifecycle_r_primary-status", outside_rel)
            .await
            .is_none(),
        "域外 id 的桥接行 MUST NOT 被级联软删（级联只吃实际命中 id）"
    );
    assert!(
        deleted_at_of(&pool, "zc_id_lifecycle_r_primary-status", inside_rel)
            .await
            .is_some(),
        "域内行级联仍生效"
    );

    hard_delete(&pool, "zc_id_lifecycle_r_primary-status", outside_rel).await;
    hard_delete(&pool, "zc_id_lifecycle_r_primary-status", inside_rel).await;
    hard_delete(&pool, "zc_id_lifecycle", outside_lc).await;
    hard_delete(&pool, "zc_id_lifecycle", inside_lc).await;
    hard_delete(&pool, "zc_id_status", outside_status).await;
    hard_delete(&pool, "zc_id_status", inside_status).await;
}
