//! `relation_catalog` / `query_relations` 真库集成测试（change `add-ai-agent-relation-search` 5.2）。
//!
//! 覆盖：声明式路径取数 + 逐跳 NGAC 行级权限（fail-closed、恒定拒绝文案）+ 输入类拒绝。
//!
//! 靶（test 库实存行 + 关系图产物实存边）：`zc_id_law --previous(fk_previous)--> zc_id_version`
//! （Forward·ToOne；源侧键 `fk_previous`，目标侧默认 `id`）。行对在运行时按声明谓词发现
//! （`l.fk_previous = v.id`），不硬编码 id——test 库重建后仍成立。
//!
//! 夹具（照 `SSO/backend/tests/ngac_list_test.rs` 的 seed_list_policies 范式）：幂等播种
//! `isahl_auth` 的 auth_users / policy_class / UA / 用户↔UA / **行级 OA**（`fk_resource=<行 id>`）/
//! association(read)。**注意**：集合 OA（`fk_resource=0`）只能给出可见集 `[0]`（无行命中），
//! 故「有权命中」用例必须播种**行级 OA**。
//!
//! 隔离：本文件独占 policy_class `default-relation-test` / UA 名 / user_id 段；拒绝用例自带
//! anchor association（关掉 bootstrap 全量短路），与并发测试互不影响。

use ai_agent::tools::executor::{QueryRelationsTool, QuerySqlTool, RelationCatalogTool};
use ai_agent::tools::{ToolCall, ToolContext, ToolResult};
use common::testing::connect_test_db;
use serde_json::json;
use sqlx::PgPool;

const PC_NAME: &str = "default-relation-test";
const UA_READER: &str = "relation-test-ua-reader";
const UA_DENIED: &str = "relation-test-ua-denied";
const UID_READER: i64 = 7_721_001;
const UID_DENIED: i64 = 7_721_002;
const UID_NO_FIXTURE: i64 = 7_721_003;
const UA_SQL_READER: &str = "relation-test-ua-sql-reader";
const UID_SQL_READER: i64 = 7_721_004;

/// 恒定拒绝文案（与实现一致；断言防漂移）。
const DENIED_TEXT: &str = "数据无权访问";

fn tool_ctx(pool: PgPool, user_id: Option<i64>) -> ToolContext {
    ToolContext {
        session_id: 1,
        user_id,
        db_pool: pool,
        allowed_schemas: vec!["isahl".to_string()],
        action_handler: None,
        form_contract: None,
        web_tools: None,
    }
}

async fn call_query_relations(ctx: &ToolContext, args: serde_json::Value) -> ToolResult {
    let call = ToolCall {
        id: "it-1".to_string(),
        name: "query_relations".to_string(),
        arguments: args,
    };
    QueryRelationsTool::execute(&call, ctx)
        .await
        .expect("工具返回 Result<_, String> 不应 Err")
}

/// 幂等播种一个测试用户：auth_users + policy_class + UA + 用户↔UA +（可选）行级 OA + read 关联。
///
/// `grants` = `(resource_type, fk_resource)` 列表；先清该 UA 的全部 association 再重建（幂等）。
async fn seed_user(pool: &PgPool, uid: i64, ua_name: &str, grants: &[(&str, i64)]) -> i64 {
    sqlx::query(
        "INSERT INTO isahl_auth.auth_users (id, username) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .bind(format!("relation-test-{uid}"))
    .execute(pool)
    .await
    .expect("播种 auth_users");

    sqlx::query("INSERT INTO isahl_auth.ngac_policy_class (o_name) VALUES ($1) ON CONFLICT (o_name) DO NOTHING")
        .bind(PC_NAME)
        .execute(pool)
        .await
        .expect("播种 policy_class");
    let pc: i64 = sqlx::query_scalar("SELECT id FROM isahl_auth.ngac_policy_class WHERE o_name=$1")
        .bind(PC_NAME)
        .fetch_one(pool)
        .await
        .expect("回查 policy_class");

    sqlx::query(
        "INSERT INTO isahl_auth.ngac_user_attribute (o_name, fk_policy_class) VALUES ($1, $2) \
         ON CONFLICT (o_name, fk_policy_class) WHERE deleted_at IS NULL DO NOTHING",
    )
    .bind(ua_name)
    .bind(pc)
    .execute(pool)
    .await
    .expect("播种 UA");
    let ua: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute \
         WHERE o_name=$1 AND fk_policy_class=$2 AND deleted_at IS NULL",
    )
    .bind(ua_name)
    .bind(pc)
    .fetch_one(pool)
    .await
    .expect("回查 UA");

    sqlx::query(
        "INSERT INTO isahl_auth.ngac_user_rr_attribute (fk_user, fk_user_attribute) \
         VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .bind(ua)
    .execute(pool)
    .await
    .expect("播种 用户↔UA");

    let right_ids: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM isahl_auth.ngac_access_right WHERE o_name='read'")
            .fetch_all(pool)
            .await
            .expect("回查 read 权利");
    assert!(
        !right_ids.is_empty(),
        "test 库 ngac_access_right MUST 含 read（夹具前提；change 后仅 read 在用）"
    );

    // 幂等：先清该 UA 全部关联再重建（重复跑不累积）
    sqlx::query("DELETE FROM isahl_auth.ngac_association WHERE fk_user_attribute = $1")
        .bind(ua)
        .execute(pool)
        .await
        .expect("清旧关联");

    for (resource_type, fk_resource) in grants {
        let oa: i64 = match sqlx::query_scalar(
            // 回查不带 deleted_at 过滤：uq_ngac_oa_resource 唯一索引跨软删行——
            // 前序 run/reset 软删的行仍占键位，漏查会 23505（final5 实测）
            "SELECT id FROM isahl_auth.ngac_object_attribute \
             WHERE resource_type=$1 AND fk_resource=$2",
        )
        .bind(resource_type)
        .bind(fk_resource)
        .fetch_optional(pool)
        .await
        .expect("回查 OA")
        {
            Some(id) => id,
            None => sqlx::query_scalar(
                "INSERT INTO isahl_auth.ngac_object_attribute \
                 (o_name, fk_policy_class, resource_type, fk_resource) \
                 VALUES ($1, $2, $3, $4) RETURNING id",
            )
            .bind(format!("{resource_type}-{fk_resource}"))
            .bind(pc)
            .bind(resource_type)
            .bind(fk_resource)
            .fetch_one(pool)
            .await
            .expect("播种行级 OA"),
        };
        sqlx::query(
            "INSERT INTO isahl_auth.ngac_association \
             (fk_user_attribute, fk_object_attribute, ak_access_rights, fk_policy_class) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(ua)
        .bind(oa)
        .bind(&right_ids)
        .bind(pc)
        .execute(pool)
        .await
        .expect("播种 association");
    }
    ua
}

/// 运行时发现的可用靶行对（声明边 + 真实行 id）。
struct Hit {
    source: &'static str,
    rel: &'static str,
    target: &'static str,
    kind: &'static str,
    source_id: i64,
    target_id: i64,
}

/// 运行时发现可用靶边（test 库真实行）：候选 = 声明图实存边，逐条以**声明谓词**
/// （relation-index 头注口径）试查首对行；全部落空 ⇒ 测试失败（不静默跳过）。
///
/// 候选串均为字面谓词（Forward：`source.local_key = target.id`；Junction：
/// `source.id = junction.junction_left AND junction.junction_right = target.id`）。
async fn discover_hit(pool: &PgPool) -> Hit {
    let candidates: &[(&'static str, &'static str, &'static str)] = &[
        (
            // 法典语料（模型种子面实存行；ZUID 量级 id，验证字符串化）
            "zc_id_law-civil-article",
            "parent",
            "SELECT s.id, t.id FROM isahl.\"zc_id_law-civil-article\" s \
             JOIN isahl.\"zc_id_law-civil\" t ON s.fk_parent = t.id \
             WHERE s.fk_parent IS NOT NULL LIMIT 1",
        ),
        (
            "zc_id_law-civil",
            "parent",
            "SELECT s.id, t.id FROM isahl.\"zc_id_law-civil\" s \
             JOIN isahl.\"zc_id_law-civil\" t ON s.fk_parent = t.id \
             WHERE s.fk_parent IS NOT NULL LIMIT 1",
        ),
        (
            "zc_id_law-common-case",
            "parent",
            "SELECT s.id, t.id FROM isahl.\"zc_id_law-common-case\" s \
             JOIN isahl.\"zc_id_law-common\" t ON s.fk_parent = t.id \
             WHERE s.fk_parent IS NOT NULL LIMIT 1",
        ),
        (
            "zc_id_law-common",
            "parent",
            "SELECT s.id, t.id FROM isahl.\"zc_id_law-common\" s \
             JOIN isahl.\"zc_id_law-common\" t ON s.fk_parent = t.id \
             WHERE s.fk_parent IS NOT NULL LIMIT 1",
        ),
    ];
    for (source, rel, probe) in candidates.iter().copied() {
        let edge = crud::relation_index::lookup_relation(source, rel)
            .unwrap_or_else(|| panic!("候选边 {source}.{rel} MUST 在声明图（产物 v10.0.40）"));
        assert!(
            matches!(edge.kind, "Forward" | "Junction"),
            "候选边形态：{}",
            edge.kind
        );
        if let Some((source_id, target_id)) = sqlx::query_as::<_, (i64, i64)>(probe)
            .fetch_optional(pool)
            .await
            .expect("靶边探针（按声明谓词试查）")
        {
            return Hit {
                source: edge.source,
                rel: edge.rel,
                target: edge.target,
                kind: edge.kind,
                source_id,
                target_id,
            };
        }
    }
    panic!("test 库未命中任何候选靶边（逐条按声明谓词试查落空）：{candidates:?}");
}

/// 用例 1（有权命中）：两表行级 read ⇒ 返回行集 + via_chain 两段 + id 语义列字符串化。
#[tokio::test]
async fn authorized_multi_table_query_returns_rows_with_stringified_ids() {
    let pool = connect_test_db().await;
    let hit = discover_hit(&pool).await;
    let edge = crud::relation_index::lookup_relation(hit.source, hit.rel).expect("声明边");
    assert_eq!(edge.target, hit.target);

    // NGAC 资源类型 = 注册面**下划线形**（`-` → `_`；与工具 `relation_resource_type`
    // 及 PEP `map_resource` 同口径）——按连字符形式播种 OA 会导致判定面零候选 ⇒ 恒定拒绝。
    let rt_source = hit.source.replace('-', "_");
    let rt_target = hit.target.replace('-', "_");
    seed_user(
        &pool,
        UID_READER,
        UA_READER,
        &[
            (rt_source.as_str(), hit.source_id),
            (rt_target.as_str(), hit.target_id),
        ],
    )
    .await;

    let ctx = tool_ctx(pool, Some(UID_READER));
    let r =
        call_query_relations(&ctx, json!({ "root_table": hit.source, "path": [hit.rel] })).await;
    assert!(
        r.success,
        "有权用户 MUST 命中（{} → {}）：{:?}",
        hit.source, hit.rel, r.error
    );

    // via_chain = 实际声明路径
    assert_eq!(r.output["root_table"], hit.source);
    assert_eq!(r.output["result_table"], hit.target);
    let chain = r.output["via_chain"].as_array().expect("via_chain 数组");
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0]["from"], hit.source);
    assert_eq!(chain[0]["rel"], hit.rel);
    assert_eq!(chain[0]["kind"], hit.kind);
    assert_eq!(chain[0]["to"], hit.target);
    if hit.kind == "Junction" {
        assert_eq!(chain[0]["junction_table"], edge.junction_table);
    }

    // 行集：可见集 = [source_id] × [target_id]，join 谓词 ⇒ 命中该行对
    let rows = r.output["rows"].as_array().expect("rows 数组");
    assert!(
        r.output["count"].as_u64().unwrap() >= 1,
        "可见行对 MUST 命中：{}",
        r.output
    );
    let hit_row = rows
        .iter()
        .find(|row| row["id"] == json!(hit.target_id.to_string()))
        .unwrap_or_else(|| panic!("结果 MUST 含目标行 {}：{}", hit.target_id, r.output));
    // ⚠️2：全部 id 语义列字符串承载（id / *_id / qk_ 族等）
    let mut id_cols = 0;
    for (key, value) in hit_row.as_object().expect("行对象") {
        let id_semantic = key == "id"
            || key.ends_with("_id")
            || key.starts_with("fk_")
            || key.starts_with("qk_")
            || key.starts_with("ck_")
            || key.starts_with("tk_");
        if id_semantic {
            assert!(
                value.is_null() || value.is_string(),
                "id 语义列 MUST 为字符串或 null：{key}={value}"
            );
            id_cols += 1;
        }
    }
    assert!(id_cols >= 1, "结果行 MUST 含 id 语义列：{hit_row}");

    // 可见性披露（ai-read-result-visibility-disclosure）：seed 的是**显式可见集** ⇒ mode=subset，
    // filtered_tables 只列表名（不含可见集 id / 条数 / reason）。
    assert_eq!(
        r.output["visibility"]["mode"], "subset",
        "显式可见集用户 MUST 披露 subset：{}",
        r.output
    );
    let filtered: Vec<&str> = r.output["visibility"]["filtered_tables"]
        .as_array()
        .expect("filtered_tables 数组")
        .iter()
        .map(|v| v.as_str().expect("表名为字符串"))
        .collect();
    assert!(
        filtered.contains(&hit.source),
        "MUST 列出被过滤的源表：{filtered:?}"
    );
    assert!(
        filtered.contains(&hit.target),
        "MUST 列出被过滤的目标表：{filtered:?}"
    );
    let mut vis_keys: Vec<&str> = r.output["visibility"]
        .as_object()
        .expect("visibility 对象")
        .keys()
        .map(String::as_str)
        .collect();
    vis_keys.sort_unstable();
    assert_eq!(
        vis_keys,
        vec!["filtered_tables", "mode"],
        "披露字段集合钉死"
    );
    // 截断披露：命中行数未触达 limit ⇒ false（不得缺省/不得 null）。
    assert_eq!(
        r.output["truncated"],
        json!(false),
        "未触顶 MUST 为 false：{}",
        r.output
    );
}

/// 用例 2（无权拒）：非 bootstrap 下用户对靶表无 association ⇒ 恒定文案，不泄露表名/可见集大小。
#[tokio::test]
async fn unauthorized_user_gets_constant_denial_without_leak() {
    let pool = connect_test_db().await;
    // anchor 关联（无关 resource_type）⇒ 关掉 bootstrap 全量短路；靶表零关联 ⇒ fail-closed。
    seed_user(&pool, UID_DENIED, UA_DENIED, &[("relation_test_anchor", 0)]).await;

    let ctx = tool_ctx(pool, Some(UID_DENIED));
    let r = call_query_relations(
        &ctx,
        json!({ "root_table": "zc_id_law", "path": ["previous"] }),
    )
    .await;
    assert!(!r.success, "无权限用户 MUST 被拒：{}", r.output);
    let err = r.error.unwrap_or_default();
    assert_eq!(err, DENIED_TEXT, "拒绝文案 MUST 恒定");
    assert_eq!(r.output["error"], DENIED_TEXT);
    assert_eq!(r.output["denied"], true);
    // 不泄露：输出不含表名/可见集大小/行数据
    let blob = r.output.to_string();
    assert!(
        !blob.contains("zc_id_law"),
        "输出 MUST NOT 泄露表名：{blob}"
    );
    assert!(!blob.contains("rows"), "输出 MUST NOT 含行数据：{blob}");
}

/// 用例 3（未知关系边）：与「数据无权访问」不同文案（schema 类错误）。
#[tokio::test]
async fn unknown_relation_is_distinct_from_permission_denial() {
    let pool = connect_test_db().await;
    let ctx = tool_ctx(pool, Some(UID_NO_FIXTURE));
    let r = call_query_relations(
        &ctx,
        json!({ "root_table": "zc_id_law", "path": ["__no_such_rel__"] }),
    )
    .await;
    assert!(!r.success);
    let err = r.error.unwrap_or_default();
    assert!(err.contains("关系不存在"), "未知边文案：{err}");
    assert_ne!(err, DENIED_TEXT, "「关系不存在」MUST 与「无权限」区分");
    assert!(!err.contains("zc_id_law") || err.contains("关系不存在"));
}

/// 用例 4（未认证）：`user_id=None` ⇒ 拒（不触碰数据）。
#[tokio::test]
async fn unauthenticated_is_rejected() {
    let pool = connect_test_db().await;
    let ctx = tool_ctx(pool, None);
    let r = call_query_relations(
        &ctx,
        json!({ "root_table": "zc_id_law", "path": ["previous"] }),
    )
    .await;
    assert!(!r.success);
    let err = r.error.unwrap_or_default();
    assert!(err.contains("未认证"), "未认证文案：{err}");
    assert_ne!(err, DENIED_TEXT);
}

/// 用例 5（入参注入）：模型自携 `user_id` ⇒ 拒（身份恒定取自认证请求）。
#[tokio::test]
async fn model_supplied_user_id_is_rejected() {
    let pool = connect_test_db().await;
    let ctx = tool_ctx(pool, Some(UID_READER));
    let r = call_query_relations(
        &ctx,
        json!({ "root_table": "zc_id_law", "path": ["previous"], "user_id": 1 }),
    )
    .await;
    assert!(!r.success);
    let err = r.error.unwrap_or_default();
    assert!(err.contains("user_id"), "注入拒绝文案：{err}");
}

/// 用例 6（深度界）：> 3 跳 ⇒ 拒（不触碰数据）。
#[tokio::test]
async fn depth_over_limit_is_rejected() {
    let pool = connect_test_db().await;
    let ctx = tool_ctx(pool, Some(UID_NO_FIXTURE));
    let r = call_query_relations(
        &ctx,
        json!({ "root_table": "zc_id_law", "path": ["previous", "previous", "previous", "previous"] }),
    )
    .await;
    assert!(!r.success);
    let err = r.error.unwrap_or_default();
    assert!(err.contains("深度"), "深度界文案：{err}");
    assert_ne!(err, DENIED_TEXT);
}

/// 附加（relation_catalog，零 DB）：列声明边 + 未知表空集。
#[tokio::test]
async fn relation_catalog_lists_declared_edges_zero_db() {
    let pool = PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").expect("懒连接池");
    let ctx = tool_ctx(pool, None);
    let call = ToolCall {
        id: "it-cat".to_string(),
        name: "relation_catalog".to_string(),
        arguments: json!({ "table": "zc_id_law" }),
    };
    let r = RelationCatalogTool::execute(&call, &ctx)
        .await
        .expect("catalog");
    assert!(r.success);
    let declared = crud::relation_index::lookup_relations("zc_id_law");
    assert_eq!(r.output["count"].as_u64().unwrap() as usize, declared.len());
    let relations = r.output["relations"].as_array().expect("relations 数组");
    let previous = relations
        .iter()
        .find(|e| e["rel"] == "previous")
        .expect("关系清单 MUST 含 previous");
    assert_eq!(previous["kind"], "Forward");
    assert_eq!(previous["card"], "ToOne");
    assert_eq!(previous["target"], "zc_id_version");
    assert_eq!(previous["local_key"], "fk_previous");

    let unknown = ToolCall {
        id: "it-cat2".to_string(),
        name: "relation_catalog".to_string(),
        arguments: json!({ "table": "__no_such_table__" }),
    };
    let r2 = RelationCatalogTool::execute(&unknown, &ctx)
        .await
        .expect("catalog2");
    assert!(r2.success);
    assert_eq!(r2.output["count"], 0);
}

/// `query_sql` 披露（`ai-read-result-visibility-disclosure` / `ai-read-truncation-disclosure`）：
/// 显式可见集 ⇒ `visibility.mode=subset` + 被过滤表名（只表名）；服务端追加守卫且未触顶 ⇒ `truncated=false`；
/// 行集只含授权行（id 字符串化）。
#[tokio::test]
async fn query_sql_discloses_row_scope_and_truncation() {
    let pool = connect_test_db().await;
    let hit = discover_hit(&pool).await;
    let rt = hit.source.replace('-', "_");
    seed_user(
        &pool,
        UID_SQL_READER,
        UA_SQL_READER,
        &[(rt.as_str(), hit.source_id)],
    )
    .await;

    let ctx = tool_ctx(pool, Some(UID_SQL_READER));
    let call = ToolCall {
        id: "sql-1".to_string(),
        name: "query_sql".to_string(),
        arguments: json!({ "sql": format!("SELECT id FROM isahl.\"{}\"", hit.source) }),
    };
    let r = QuerySqlTool::execute(&call, &ctx)
        .await
        .expect("工具返回 Result<_, String> 不应 Err");
    assert!(r.success, "有权用户 MUST 可查：{:?}", r.error);

    assert_eq!(
        r.output["visibility"]["mode"], "subset",
        "显式可见集 MUST 披露 subset：{}",
        r.output
    );
    let filtered: Vec<&str> = r.output["visibility"]["filtered_tables"]
        .as_array()
        .expect("filtered_tables 数组")
        .iter()
        .map(|v| v.as_str().expect("表名为字符串"))
        .collect();
    assert_eq!(
        filtered,
        vec![hit.source],
        "MUST 只列被过滤的基表名（不含 schema/id/条数）：{}",
        r.output
    );
    assert_eq!(
        r.output["truncated"],
        json!(false),
        "无自带 LIMIT 且未触顶 ⇒ false（非 null）：{}",
        r.output
    );

    let rows = r.output["rows"].as_array().expect("rows 数组");
    assert!(!rows.is_empty(), "授权行 MUST 可见：{}", r.output);
    for row in rows {
        assert_eq!(
            row["id"],
            json!(hit.source_id.to_string()),
            "可见集外行 MUST NOT 出现（id 字符串化）：{row}"
        );
    }
}
