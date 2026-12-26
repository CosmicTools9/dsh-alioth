//! 列表过滤 / 排序字段校验契约测试（真实测试库 `aliothstudio_test`）。
//!
//! 契约来源：capability `entity-list-field-validation`
//! （`list-query-fields-validated-before-sql` / `list-query-field-set-from-entity-declaration` /
//! `known-list-query-fields-preserve-legacy-behavior`）；守门载体 `docs/specs/BACKEND_FRAMEWORK.md` §7.3.6。
//!
//! 背景：此前读径只做字符集格式校验，格式合法但不存在的 `filter_field` / `sort_field` 直达 SQL
//! ⇒ PG「列不存在」⇒ 500 + `[crud] list 失败` 错误日志。修复 = 构造 SQL 之前按实体声明面校验，
//! 不在集合内 ⇒ `AliothError::Validation`（400 / `VALIDATION_ERROR`）。
//!
//! 覆盖：
//! ① 未知 `filter_field` ⇒ `Validation`（400 / `VALIDATION_ERROR`），未执行 SQL
//! ② 经 `column_renames` 映射的字段通过校验，结果与物理列过滤逐字一致
//! ③ 未知 `sort_field` ⇒ `Validation`
//! ④ 物理列过滤 / 排序结果不变（与直算 SQL 一致）
//! ⑤ `SELECT_FIELDS` 投影别名仍可排序（ORDER BY 可引用输出列名）
//! ⑥ 格式非法字段维持静默忽略（不进 SQL、不报错）
//! ⑦ 四个列表读径同源拒绝（`list` / `list_with_rls` / `list_refs` / `list_refs_with_rls`）
//! ⑧ 代码内自建条件（`QueryBuilder::new().filter`）不受校验
//! ⑨ 列元数据不可达（表不存在 ⇒ 列类型表为空）时放行

use actix_web::body::MessageBody;
use actix_web::http::StatusCode;
use actix_web::ResponseError;
use common::testing::{cleanup_run_plan, connect_test_db, run_tag, CleanupTarget};
use common::{AliothError, ListQuery};
use crud::entity::Identifiable;
use crud::filter::Filter;
use crud::generic_repository::GenericRepository;
use crud::query_builder::QueryBuilder;
use crud::{AliothDbEntity, HasReferenceJoins, ReferenceJoin};
use sqlx::PgPool;

/// 与 `row_filter_tests.rs` 共享同一张物理表；本文件只按 run tag 断言自己插入的行（不对全表计数）。
const TEST_TABLE: &str = r#""isahl"."zc_id_stus-project""#;

const CLEANUP_TARGETS: &[CleanupTarget<'static>] =
    &[CleanupTarget::new("isahl", "zc_id_stus-project", "notice")];

macro_rules! row {
    ($name:ident) => {
        #[derive(sqlx::FromRow, serde::Serialize, Clone, Debug)]
        struct $name {
            id: i64,
            notice: Option<String>,
            code: Option<String>,
            #[sqlx(default)]
            #[serde(rename = "_refs")]
            _refs: Option<serde_json::Value>,
        }
        impl Identifiable for $name {
            fn id(&self) -> i64 {
                self.id
            }
        }
        impl HasReferenceJoins for $name {
            fn reference_joins() -> Vec<ReferenceJoin> {
                vec![]
            }
        }
    };
}

row!(PlainEntity);
impl AliothDbEntity for PlainEntity {
    fn table_name() -> &'static str {
        TEST_TABLE
    }
    const SELECT_FIELDS: &'static str = "id, notice, code";
    const ENTITY_NAME: &'static str = "test-list-field-plain";
    const SOFT_DELETE: bool = true;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice"];
}

row!(RenamedEntity);
impl AliothDbEntity for RenamedEntity {
    fn table_name() -> &'static str {
        TEST_TABLE
    }
    const SELECT_FIELDS: &'static str = "id, notice, code";
    const ENTITY_NAME: &'static str = "test-list-field-renamed";
    const SOFT_DELETE: bool = true;
    /// DTO 字段名 `title` → 物理列 `notice`
    fn column_renames() -> Vec<(&'static str, &'static str)> {
        vec![("title", "notice")]
    }
}

/// 投影别名实体：`notice AS name`（struct 字段经 `sqlx(rename)` 对齐输出列名）。
#[derive(sqlx::FromRow, serde::Serialize, Clone, Debug)]
struct AliasedEntity {
    id: i64,
    #[sqlx(rename = "name")]
    notice: Option<String>,
    code: Option<String>,
    #[sqlx(default)]
    #[serde(rename = "_refs")]
    _refs: Option<serde_json::Value>,
}
impl Identifiable for AliasedEntity {
    fn id(&self) -> i64 {
        self.id
    }
}
impl HasReferenceJoins for AliasedEntity {
    fn reference_joins() -> Vec<ReferenceJoin> {
        vec![]
    }
}
impl AliothDbEntity for AliasedEntity {
    fn table_name() -> &'static str {
        TEST_TABLE
    }
    const SELECT_FIELDS: &'static str = "id, notice AS name, code";
    const ENTITY_NAME: &'static str = "test-list-field-aliased";
    const SOFT_DELETE: bool = true;
}

/// 表不存在 ⇒ `column_types::resolve` 返回空表（降级放行面）。
#[derive(sqlx::FromRow, serde::Serialize, Clone, Debug)]
struct MissingTableEntity {
    id: i64,
}
impl Identifiable for MissingTableEntity {
    fn id(&self) -> i64 {
        self.id
    }
}
impl HasReferenceJoins for MissingTableEntity {
    fn reference_joins() -> Vec<ReferenceJoin> {
        vec![]
    }
}
impl AliothDbEntity for MissingTableEntity {
    fn table_name() -> &'static str {
        r#""isahl"."zc_id_lft-nonexistent""#
    }
    const SELECT_FIELDS: &'static str = "id";
    const ENTITY_NAME: &'static str = "test-list-field-missing-table";
    const SOFT_DELETE: bool = true;
}

fn filtered(field: &str, op: &str, value: &str) -> ListQuery {
    ListQuery {
        filter_field: Some(field.to_string()),
        filter_op: Some(op.to_string()),
        filter_value: Some(value.to_string()),
        ..Default::default()
    }
}

fn sorted(field: &str, order: &str) -> ListQuery {
    ListQuery {
        sort_field: Some(field.to_string()),
        sort_order: Some(order.to_string()),
        ..Default::default()
    }
}

async fn insert_row(pool: &PgPool, notice: &str, code: Option<&str>) -> i64 {
    sqlx::query_scalar::<_, i64>(
        r#"INSERT INTO isahl."zc_id_stus-project" (notice, code, flag) VALUES ($1, $2, 'doing') RETURNING id"#,
    )
    .bind(notice)
    .bind(code)
    .fetch_one(pool)
    .await
    .expect("insert test row")
}

async fn cleanup(pool: &PgPool, tag: &str) {
    cleanup_run_plan(pool, tag, &[], CLEANUP_TARGETS, &[])
        .await
        .expect("cleanup test rows");
}

/// 断言错误为「字段校验 400」：变体 `Validation`、`field` 为给定 wire 键、HTTP 400、错误码 `VALIDATION_ERROR`。
fn assert_validation(err: &AliothError, wire_key: &str, field: &str, entity: &str) {
    match err {
        AliothError::Validation { field: f, message } => {
            assert_eq!(f, wire_key, "field MUST 为 wire 键名");
            assert!(
                message.contains(&format!("`{field}`")),
                "消息 MUST 点名请求字段：{message}"
            );
            assert!(message.contains(entity), "消息 MUST 点名实体：{message}");
        }
        other => panic!("期望 Validation（校验先于 SQL），实际 {other:?}"),
    }
    assert_eq!(err.status_code(), StatusCode::BAD_REQUEST);
    let body = err
        .error_response()
        .into_body()
        .try_into_bytes()
        .expect("error body");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("error body json");
    assert_eq!(json["code"], "VALIDATION_ERROR");
}

/// ① 未知过滤字段：400 / `VALIDATION_ERROR`，且未执行 SQL（错误不是 `Database` 变体）。
#[tokio::test]
async fn unknown_filter_field_rejected_before_sql() {
    let pool = connect_test_db().await;
    // 读面 DTO 字段 `status`：格式合法、非物理列、不在声明面
    let err = QueryBuilder::<PlainEntity>::from_list_query(&pool, &filtered("status", "eq", "x"))
        .fetch(1, 20)
        .await
        .expect_err("未知字段 MUST 被拒");
    assert_validation(&err, "filter_field", "status", "test-list-field-plain");

    // `created_at` 是物理列但未投影到 SELECT_FIELDS ⇒ 仍属合法（物理列集合，行为同旧）
    QueryBuilder::<PlainEntity>::from_list_query(
        &pool,
        &filtered("created_at", "gte", "2020-01-01T00:00:00Z"),
    )
    .fetch(1, 20)
    .await
    .expect("未投影的物理列 MUST 通过校验（既有行为）");

    // `name` 不是本实体的投影别名（PlainEntity 无别名）⇒ 拒
    let err = QueryBuilder::<PlainEntity>::from_list_query(&pool, &filtered("name", "eq", "x"))
        .fetch(1, 20)
        .await
        .expect_err("非本实体声明的别名 MUST 被拒");
    assert_validation(&err, "filter_field", "name", "test-list-field-plain");
}

/// ② 经 `column_renames` 映射的字段通过校验，结果与直接按物理列过滤逐字一致。
#[tokio::test]
async fn column_renamed_filter_matches_physical_column() {
    let pool = connect_test_db().await;
    let tag = run_tag();
    let hit = insert_row(&pool, &format!("LFT-{tag}-hit"), Some("LFT-A")).await;
    let _miss = insert_row(&pool, &format!("LFT-{tag}-miss"), Some("LFT-B")).await;

    let via_dto = QueryBuilder::<RenamedEntity>::from_list_query(
        &pool,
        &filtered("title", "like", &format!("%{tag}-hit")),
    )
    .fetch(1, 20)
    .await
    .expect("经 column_renames 映射的字段 MUST 通过校验");
    let via_column = QueryBuilder::<RenamedEntity>::from_list_query(
        &pool,
        &filtered("notice", "like", &format!("%{tag}-hit")),
    )
    .fetch(1, 20)
    .await
    .expect("物理列过滤");

    let ids = |items: &[RenamedEntity]| -> Vec<i64> { items.iter().map(|e| e.id()).collect() };
    assert_eq!(ids(&via_dto.items), vec![hit]);
    assert_eq!(
        ids(&via_dto.items),
        ids(&via_column.items),
        "映射字段与物理列结果 MUST 逐字一致"
    );
    assert_eq!(via_dto.total, via_column.total);

    // `title` 是 DTO 名而非物理列 ⇒ 未经 `column_renames` 声明的实体拿它过滤 MUST 被拒
    let err = QueryBuilder::<PlainEntity>::from_list_query(&pool, &filtered("title", "eq", "x"))
        .fetch(1, 20)
        .await
        .expect_err("未声明的 DTO 名 MUST 被拒");
    assert_validation(&err, "filter_field", "title", "test-list-field-plain");

    cleanup(&pool, &tag).await;
}

/// ③ 未知排序字段：400 / `VALIDATION_ERROR`。
#[tokio::test]
async fn unknown_sort_field_rejected_before_sql() {
    let pool = connect_test_db().await;
    let err = QueryBuilder::<PlainEntity>::from_list_query(&pool, &sorted("priority", "desc"))
        .fetch(1, 20)
        .await
        .expect_err("未知排序字段 MUST 被拒");
    assert_validation(&err, "sort_field", "priority", "test-list-field-plain");
}

/// ④ 物理列过滤 / 排序结果不变：与直算 SQL 逐条一致。
#[tokio::test]
async fn physical_column_filter_and_sort_unchanged() {
    let pool = connect_test_db().await;
    let tag = run_tag();
    let first = insert_row(&pool, &format!("LFT-{tag}-b"), Some(&format!("{tag}-2"))).await;
    let second = insert_row(&pool, &format!("LFT-{tag}-a"), Some(&format!("{tag}-1"))).await;

    let mut q = filtered("code", "like", &format!("%{tag}-%"));
    q.sort_field = Some("id".to_string());
    q.sort_order = Some("desc".to_string());
    let resp = QueryBuilder::<PlainEntity>::from_list_query(&pool, &q)
        .fetch(1, 20)
        .await
        .expect("物理列过滤 + 排序 MUST 通过校验");
    let ids: Vec<i64> = resp.items.iter().map(|e| e.id()).collect();
    assert_eq!(ids, vec![second, first], "按 id 降序");
    assert_eq!(resp.total, 2);

    // 与直算 SQL 同口径（活动行 + tag 前缀）
    let expected: Vec<i64> = sqlx::query_scalar::<_, i64>(
        r#"SELECT id FROM isahl."zc_id_stus-project"
           WHERE deleted_at IS NULL AND code::text LIKE $1 ORDER BY id DESC"#,
    )
    .bind(format!("%{tag}-%"))
    .fetch_all(&pool)
    .await
    .expect("baseline sql");
    assert_eq!(ids, expected);

    cleanup(&pool, &tag).await;
}

/// ⑤ 投影别名仍可排序：`notice AS name` ⇒ `sort_field=name` 放行并按该输出列排序（既有能力）。
#[tokio::test]
async fn select_field_alias_still_sortable() {
    let pool = connect_test_db().await;
    let tag = run_tag();
    let _b = insert_row(&pool, &format!("LFT-{tag}-b"), None).await;
    let _a = insert_row(&pool, &format!("LFT-{tag}-a"), None).await;

    let resp = QueryBuilder::<AliasedEntity>::from_list_query(&pool, &sorted("name", "asc"))
        .fetch(1, 500)
        .await
        .expect("投影别名排序 MUST 放行（ORDER BY 可引用输出列名）");
    let mine: Vec<(i64, Option<String>)> = resp
        .items
        .iter()
        .filter(|e| e.notice.as_deref().is_some_and(|n| n.contains(&tag)))
        .map(|e| (e.id(), e.notice.clone()))
        .collect();
    assert_eq!(mine.len(), 2);
    assert!(
        mine[0].1.as_deref() < mine[1].1.as_deref(),
        "按 notice 升序：{:?}",
        mine
    );

    // 别名对过滤不可用（WHERE 不能引用输出列名）⇒ 属声明面、校验放行（既有行为，非 400）
    let res = QueryBuilder::<AliasedEntity>::from_list_query(&pool, &filtered("name", "eq", "x"))
        .fetch(1, 20)
        .await;
    assert!(
        !matches!(res, Err(AliothError::Validation { .. })),
        "投影别名属合法字段集合，MUST NOT 被存在性校验判为 400：{:?}",
        res.as_ref().err()
    );

    cleanup(&pool, &tag).await;
}

/// ⑥ 格式非法字段维持既有静默忽略：不进 SQL、不报错，更不因存在性校验转为 400。
#[tokio::test]
async fn malformed_field_keeps_silent_ignore() {
    let pool = connect_test_db().await;
    for field in ["Status", "a;b", " status", ""] {
        let res = QueryBuilder::<PlainEntity>::from_list_query(&pool, &filtered(field, "eq", "x"))
            .fetch(1, 1)
            .await;
        assert!(
            res.is_ok(),
            "格式非法的 `filter_field={field:?}` MUST 维持静默忽略：{:?}",
            res.as_ref().err()
        );
    }
    for field in ["Id", "a;b", ""] {
        let res = QueryBuilder::<PlainEntity>::from_list_query(&pool, &sorted(field, "desc"))
            .fetch(1, 1)
            .await;
        assert!(
            res.is_ok(),
            "格式非法的 `sort_field={field:?}` MUST 维持静默忽略：{:?}",
            res.as_ref().err()
        );
    }
}

/// ⑦ 四个列表读径同源拒绝：不存在「某读径 400、另一读径 500」的分裂。
#[tokio::test]
async fn all_four_list_paths_reject_consistently() {
    let pool = connect_test_db().await;
    let repo = GenericRepository::<PlainEntity>::new(pool.clone());
    let q = filtered("status", "eq", "x");

    for (path, err) in [
        ("list", repo.list(&q).await.expect_err("list")),
        (
            "list_with_rls",
            repo.list_with_rls(&q, None, None)
                .await
                .expect_err("list_with_rls"),
        ),
        (
            "list_refs",
            repo.list_refs(&q).await.expect_err("list_refs"),
        ),
        (
            "list_refs_with_rls",
            repo.list_refs_with_rls(&q, None, None)
                .await
                .expect_err("list_refs_with_rls"),
        ),
    ] {
        assert_validation(&err, "filter_field", "status", "test-list-field-plain");
        assert!(
            !matches!(err, AliothError::Database(_)),
            "{path} MUST NOT 下推 SQL（得到 Database 错误）"
        );
    }

    let q = sorted("priority", "desc");
    assert_validation(
        &repo.list(&q).await.expect_err("list"),
        "sort_field",
        "priority",
        "test-list-field-plain",
    );
    assert_validation(
        &repo.list_refs(&q).await.expect_err("list_refs"),
        "sort_field",
        "priority",
        "test-list-field-plain",
    );
}

/// ⑧ 代码内自建条件（非 `ListQuery` 来源）不受校验：字段错误按既有路径暴露（非 400）。
#[tokio::test]
async fn code_built_conditions_are_not_validated() {
    let pool = connect_test_db().await;
    let res = QueryBuilder::<PlainEntity>::new(&pool)
        .filter(Filter {
            field: "status".to_string(),
            op: "eq".to_string(),
            value: "x".to_string(),
        })
        .fetch(1, 1)
        .await;
    assert!(
        !matches!(res, Err(AliothError::Validation { .. })),
        "代码内构造的条件 MUST NOT 被字段校验拒绝：{:?}",
        res.as_ref().err()
    );
}

/// ⑨ 列元数据不可达（表不存在 ⇒ 列类型表为空）时放行：行为同校验引入前。
#[tokio::test]
async fn empty_column_metadata_is_not_validated() {
    let pool = connect_test_db().await;
    let res =
        QueryBuilder::<MissingTableEntity>::from_list_query(&pool, &filtered("status", "eq", "x"))
            .fetch(1, 1)
            .await;
    assert!(
        !matches!(res, Err(AliothError::Validation { .. })),
        "列类型表为空 MUST 放行（不把请求判为字段校验 400）：{:?}",
        res.as_ref().err()
    );
}
