//! transaction_chain_test — 只读交易链装配（change `add-cta-investigation-evidence-loop` Task 5）。
//!
//! 覆盖（brief Step 1）：
//! 1. 事实/候选/确认边：边类型严格 `fact | candidate | confirmed`——fact 边来自可见 canonical
//!    事实的真实锚关系；candidate 边来自 Task 4 候选行（promoted，factId 指向链上事实），
//!    候选自身绝不进入正式交易读径（canonical 谓词隔离）；confirmed 边 = 因果结论边
//!    （`zc_id_event_rr_reason`，causal_links 可见性）。
//! 2. 缺口：缺时间/场所/对手方 ⇒ 显式 `gaps`，不生成无依据节点或位置（design D5）。
//! 3. 不同观察筛选/不可见：RLS 两段交集（canonical 谓词 + 逐资源类型可见集）在装配前下推；
//!    隐藏记录存在与否的链响应**逐字节一致**——隐藏行数/候选缺失不得泄露不可见关系
//!    （Review Focus 4；design D6 末段同约束交易链）。
//! 4. 来源回跳：`SourceArtifact → ContentFragment → ExtractionRun → MappingDecision →
//!    ExchangeFact` 全链解析；任一跳不可见 ⇒ 与「该跳不存在」同形（`incomplete`，无原因披露）。
//! 5. 修正失效（读面）：同 code 追加版本 ⇒ 旧版本节点 `basisStatus=basis-changed` +
//!    `replacementId`；替换版本对调用者不可见 ⇒ 旧版本仍呈现 current（不泄露不可见替换）。
//!
//! 纪律（Global Constraints）：`common::testing` + 真实注册路由；可见性经 `resolve_visible_ids`
//! （服务端三态， observation 同口径——不依赖 header 作为唯一判定面）；run 级唯一 id 段 +
//! 串行 + 成功/失败均只清本 run；禁止 TRUNCATE / `#[sqlx::test]`；ID 全程字符串。

use actix_web::dev::Service as _;
use actix_web::{http::Method, test as httptest, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;

const SEGMENT: i64 = 20_000;

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// run 级唯一 id 段基址（9.3e18：高于演示种子/运行时雪花 id；与他 suite 段位错开）。
fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_100_000_000_000_000_000 + micros * 100_000
}

/// 只清本 run（`id ∈ [base, base + SEGMENT)` + 本 suite 专属码前缀/UA 前缀）；禁止 TRUNCATE。
/// 叶表先清（DELETE 父表不级联到继承子表），NGAC 面最后清。
async fn purge_run(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for (sql, bounded) in [
        // 继承叶表（even-log：候选/片段/回执行；本 run 段显式 id）
        (
            r#"DELETE FROM isahl."zc_id_even-log" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // 父表事件行（canonical 事实夹具）
        (
            r#"DELETE FROM isahl.zc_id_event WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // 场所 / 主体锚
        (
            r#"DELETE FROM isahl.zc_id_place WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_subj-org" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // 标量真值（date/amount）
        (
            r#"DELETE FROM isahl."zc_id_scal-date" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_scal-amount" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // 抽取管线（ext-adapter 载体，本 suite 段）
        (
            r#"DELETE FROM ext_cta_extract.extraction_run WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM ext_cta_extract.content_fragment WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM ext_cta_extract.candidate_fact WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM ext_cta_source.source_artifact WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // 因果结论边（rr_reason）
        (
            r#"DELETE FROM isahl.zc_id_event_rr_reason WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // 案件行
        (
            r#"DELETE FROM isahl."zc_id_prjt-inte_ctrl-case" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // NGAC 关联 + 行 OA（按本 run 段资源）
        (
            r#"DELETE FROM isahl_auth.ngac_association a USING isahl_auth.ngac_object_attribute oa
                WHERE a.fk_object_attribute = oa.id
                  AND oa.fk_resource >= $1 AND oa.fk_resource < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE fk_resource >= $1 AND fk_resource < $2"#,
            true,
        ),
        // 本 suite UA / 用户
        (
            r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 'm5-ch-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 'm5-ch-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.auth_users WHERE username LIKE 'm5-ch-%'"#,
            false,
        ),
    ] {
        let mut step = ::common::testing::CleanupStep::new(sql);
        if bounded {
            step = step.id(base).id(hi);
        }
        ::common::testing::cleanup_steps(pool, &[step])
            .await
            .expect("清理本 run 夹具 MUST 成功（失败即红，不得静默残留）");
    }
}

/// 封装：连接测试库 → 串行互斥 → 跑用例 → 无论成败清本 run → 重抛 panic。
macro_rules! with_run {
    ($pool:ident, $base:ident, $body:expr) => {{
        let _serial = SERIAL.lock().await;
        let pool = connect_test_db().await;
        alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
            .await
            .expect("ext 夹具表");
        alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
            .await
            .expect("ext 夹具表");
        let base = run_base();
        let outcome = {
            let body_pool = pool.clone();
            let local = tokio::task::LocalSet::new();
            local
                .run_until(async move {
                    tokio::task::spawn_local(async move {
                        let $pool = body_pool;
                        let $base = base;
                        $body.await;
                    })
                    .await
                })
                .await
        };
        purge_run(&pool, base).await;
        pool.close().await;
        if let Err(err) = outcome {
            if err.is_panic() {
                std::panic::resume_unwind(err.into_panic());
            }
        }
    }};
}

// ── 夹具（与真实写径同形；NGAC 授权 = 夹具面，业务读径不扇出授权）──────────────

/// 集合 OA 覆盖 + 集合级读授权。
async fn grant_collection(pool: &PgPool, ua: &str, types: &[&str]) {
    let owned: Vec<String> = types.iter().map(|s| (*s).to_string()).collect();
    common::ngac_grants::ensure_org_resource_coverage(pool, &owned)
        .await
        .expect("注册资源类型集合 OA");
    for rt in types {
        common::ngac_grants::grant_rights(pool, rt, 0, ua, &["read"])
            .await
            .expect("授予集合读");
    }
}

/// 行 OA + 行级读授权（OA MUST 先于授权落 association）。
async fn grant_row(pool: &PgPool, ua: &str, resource_type: &str, resource_id: i64) {
    common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("{resource_type}-{resource_id}"),
            resource_type,
            resource_id,
            resource_identifier: Some(resource_type),
            created_by: Some(1),
            policy_class_name: Some("default"),
        },
    )
    .await
    .expect("注册行 OA");
    common::ngac_grants::grant_rights(pool, resource_type, resource_id, ua, &["read"])
        .await
        .expect("授予行读");
}

/// 非 admin 测试用户 + 专属 UA（挂接后返回 UA 名）。
async fn setup_user(pool: &PgPool, username: &str) -> (i64, String) {
    let user_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl_auth.auth_users (id, username, created_at, updated_at)
           VALUES (isahl.gen_next_zuid(), $1, NOW(), NOW()) RETURNING id"#,
    )
    .bind(username)
    .fetch_one(pool)
    .await
    .expect("建非 admin 测试用户");
    let ua = format!("m5-ch-ua-{username}");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_attribute
               (id, o_name, fk_policy_class, created_at, updated_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1,
                  (SELECT fk_policy_class FROM isahl_auth.ngac_user_attribute
                    WHERE o_name = 'admin' AND deleted_at IS NULL LIMIT 1),
                  NOW(), NOW(), 1
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_user_attribute WHERE o_name = $1 AND deleted_at IS NULL)"#,
    )
    .bind(&ua)
    .execute(pool)
    .await
    .expect("建 UA");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, $2, ua.id, NOW(), 1
             FROM isahl_auth.ngac_user_attribute ua
            WHERE ua.o_name = $3 AND NOT EXISTS (
                  SELECT 1 FROM isahl_auth.ngac_user_rr_attribute r
                   WHERE r.fk_user = $2 AND r.fk_user_attribute = ua.id AND r.deleted_at IS NULL)"#,
    )
    .bind(format!("{ua}-assign"))
    .bind(user_id)
    .bind(&ua)
    .execute(pool)
    .await
    .expect("挂接 UA");
    (user_id, ua)
}

async fn insert_case(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prjt-inte_ctrl-case"
               (id, code, notice, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'WW' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FBC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EY' AND deleted_at IS NULL),
                   1)"#,
    )
    .bind(id)
    .bind(format!("M5-CH-CASE-{id}"))
    .bind(format!("交易链案件 {id}"))
    .execute(pool)
    .await
    .expect("插入案件夹具");
}

async fn insert_place(pool: &PgPool, id: i64, notice: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stor-plc-area"
               (id, code, notice, created_by_id, updated_by_id, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'PFB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FH' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M5-CH-PLACE-{id}"))
    .bind(notice)
    .execute(pool)
    .await
    .expect("插入场所夹具");
}

async fn insert_subject(pool: &PgPool, id: i64, notice: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_orga-non-banking-legal"
               (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M5-CH-SUBJ-{id}"))
    .bind(notice)
    .execute(pool)
    .await
    .expect("插入主体夹具");
}

async fn insert_scalar_date(pool: &PgPool, id: i64, mark: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_scal-date" (id, mark, created_at, updated_at, created_by_id)
           VALUES ($1, $2::numeric, NOW(), NOW(), 1)"#,
    )
    .bind(id)
    .bind(mark)
    .execute(pool)
    .await
    .expect("插入日期标量");
}

async fn insert_scalar_amount(pool: &PgPool, id: i64, mark: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_scal-amount" (id, mark, created_at, updated_at, created_by_id)
           VALUES ($1, $2::numeric, NOW(), NOW(), 1)"#,
    )
    .bind(id)
    .bind(mark)
    .execute(pool)
    .await
    .expect("插入金额标量");
}

/// canonical 事实夹具（坐标 TX/FHC/↓_EP + 数组 timeline；生产写径 = materialize_exchange_fact）。
#[allow(clippy::too_many_arguments)]
async fn insert_fact(
    pool: &PgPool,
    id: i64,
    code: &str,
    date_id: Option<i64>,
    place: Option<i64>,
    subject: Option<i64>,
    amount_id: Option<i64>,
) {
    let mut step = json!({"at": "2026-01-05T09:00:00Z", "step": 1, "label": code});
    if let Some(a) = amount_id {
        step["amountId"] = json!(a.to_string());
    }
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, qk_date, fk_place, fk_subject, timeline,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL),
                   1)"#,
    )
    .bind(id)
    .bind(code)
    .bind(format!("链事实 {code}"))
    .bind(date_id)
    .bind(place)
    .bind(subject)
    .bind(json!([step]))
    .execute(pool)
    .await
    .expect("插入 canonical 事实夹具");
}

/// 多步 canonical 事实（用于任一步金额命中语义回归）。
async fn insert_fact_multi(
    pool: &PgPool,
    id: i64,
    code: &str,
    date_id: Option<i64>,
    place: Option<i64>,
    subject: Option<i64>,
    amount_ids: &[i64],
) {
    let steps: Vec<serde_json::Value> = amount_ids
        .iter()
        .enumerate()
        .map(|(index, amount_id)| {
            json!({
                "at": format!("2026-02-{:02}T09:00:00Z", index + 1),
                "step": index + 1,
                "label": code,
                "amountId": amount_id.to_string(),
            })
        })
        .collect();
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, qk_date, fk_place, fk_subject, timeline,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL),
                   1)"#,
    )
    .bind(id)
    .bind(code)
    .bind(format!("链事实 {code}"))
    .bind(date_id)
    .bind(place)
    .bind(subject)
    .bind(json!(steps))
    .execute(pool)
    .await
    .expect("插入多步 canonical 事实夹具");
}

/// 候选行夹具（CF- 码 + dk_* 留空 + object timeline；promoted 形态同 Task 4 mark_candidate_promoted）。
async fn insert_candidate(
    pool: &PgPool,
    id: i64,
    run_id: i64,
    file_id: i64,
    fact_id: i64,
    reviewer_id: i64,
    fragment_ids: &[i64],
) {
    let fragment_refs: Vec<String> = fragment_ids.iter().map(|f| f.to_string()).collect();
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.candidate_fact
               (id, code, run_id, file_id, notice, summary, timeline, created_by_id)
           VALUES ($1, $2, $3, $4, '候选：交易', 'rule/v1', $5, 1)"#,
    )
    .bind(id)
    .bind(format!("CF-M5-{id}"))
    .bind(run_id)
    .bind(file_id)
    .bind(json!({
        "kind": "candidate-fact",
        "runId": run_id.to_string(),
        "fragmentIds": fragment_refs,
        "proposed": {"kind": "amount", "amountText": "100"},
        "confidence": 0.9,
        "reviewRequired": false,
        "reviewStatus": "promoted",
        "proposer": "rule/v1",
        "proposedAt": "2026-01-06T08:00:00Z",
        "factId": fact_id.to_string(),
        "promotedAt": "2026-01-06T09:00:00Z",
        "reviewerId": reviewer_id.to_string()
    }))
    .execute(pool)
    .await
    .expect("插入候选夹具");
}

/// 片段行夹具（FR- 码；ak_source=[run]，ak_attachment=[file]，locator 入 timeline）。
async fn insert_fragment(pool: &PgPool, id: i64, run_id: i64, file_id: i64, line: u32) {
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.content_fragment
               (id, code, run_id, file_id, notice, body, timeline, created_by_id)
           VALUES ($1, $2, $3, $4, 'text:1', '片段文本', $5, 1)"#,
    )
    .bind(id)
    .bind(format!("FR-M5-{id}"))
    .bind(run_id)
    .bind(file_id)
    .bind(json!({
        "kind": "extraction-fragment",
        "runId": run_id.to_string(),
        "locator": {"type": "text", "line": line, "lineEnd": line, "charStart": 0, "charEnd": 10},
        "truncated": false,
        "extractor": "line-splitter/v1",
        "extractedAt": "2026-01-06T07:00:00Z"
    }))
    .execute(pool)
    .await
    .expect("插入片段夹具");
}

/// 抽取运行行夹具（XR- 码；meta.pipeline.artifactId 指向回执行）。
async fn insert_run(pool: &PgPool, id: i64, artifact_id: i64, file_id: i64) {
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.extraction_run
               (id, code, notice, meta, created_by_id, updated_by_id)
           VALUES ($1, $2, '链回跳抽取运行', $3, 1, 1)"#,
    )
    .bind(id)
    .bind(format!("XR-M5-{id}"))
    .bind(json!({
        "pipeline": {
            "kind": "extraction-run",
            "steps": ["create", "execute", "review", "promote"],
            "artifactId": artifact_id.to_string(),
            "fileId": file_id.to_string()
        },
        "sourceKind": "artifact"
    }))
    .execute(pool)
    .await
    .expect("插入抽取运行夹具");
}

/// 原件接收回执夹具（SA- 码；ak_attachment=[file]）。
async fn insert_artifact(pool: &PgPool, id: i64, file_id: i64) {
    sqlx::query(
        r#"INSERT INTO ext_cta_source.source_artifact
               (id, code, classification, comments, file_id, source_endpoint_id, timeline, created_by_id)
           VALUES ($1, $2, 'internal', 'source_endpoint=9; classification=internal', $3, $4,
                   $5, 1)"#,
    )
    .bind(id)
    .bind(format!("SA-M5-{id}"))
    .bind(file_id)
    .bind(base_plus_id(id))
    .bind(json!([{"at": "2026-01-05T09:00:00Z", "step": 1, "label": "acquired"}]))
    .execute(pool)
    .await
    .expect("插入原件回执夹具");
}

/// ak_source 的占位锚（非本 run 段资源，避免误注册 OA；purge 只按段清资源行不受影响）。
fn base_plus_id(id: i64) -> i64 {
    1_000_000_000_000_000 + (id % 1_000)
}

/// 因果结论边夹具（rr_reason；人工确认边）。
async fn insert_causal_link(pool: &PgPool, id: i64, cause: i64, effect: i64) {
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_event_rr_reason
               (id, code, notice, ref_left, ref_right, qk_period, created_by_id)
           VALUES ($1, $2, '人工确认因果', $3, $4, 80, 1)"#,
    )
    .bind(id)
    .bind(format!("M5-CH-LINK-{id}"))
    .bind(cause)
    .bind(effect)
    .execute(pool)
    .await
    .expect("插入因果边夹具");
}

// ── 请求工具 ─────────────────────────────────────────────────────────────────

async fn call_chain(pool: &PgPool, user: i64, query: &str) -> (u16, Value) {
    let ctx = RequestContext::with_username(user, "m5-ch@test.local", "m5-ch");
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_spacetime::register_service_routes),
    )
    .await;
    let uri = format!("/service/exchange-spacetime/exchange-events/transaction-chain{query}");
    let resp =
        httptest::call_service(&app, httptest::TestRequest::get().uri(&uri).to_request()).await;
    let status = resp.status().as_u16();
    let bytes = httptest::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn call_chain_method(pool: &PgPool, user: i64, method: Method, query: &str) -> (u16, Value) {
    let ctx = RequestContext::with_username(user, "m5-ch@test.local", "m5-ch");
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_spacetime::register_service_routes),
    )
    .await;
    let uri = format!("/service/exchange-spacetime/exchange-events/transaction-chain{query}");
    let resp = httptest::call_service(
        &app,
        httptest::TestRequest::default()
            .method(method)
            .uri(&uri)
            .to_request(),
    )
    .await;
    let status = resp.status().as_u16();
    let bytes = httptest::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

// ── 断言工具 ─────────────────────────────────────────────────────────────────

fn node_ids(body: &Value, kind: &str) -> Vec<String> {
    body["nodes"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .filter(|n| n["kind"] == json!(kind))
        .filter_map(|n| n["id"].as_str().map(str::to_string))
        .collect()
}

fn edges_of_type(body: &Value, edge_type: &str) -> Vec<Value> {
    body["edges"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .filter(|e| e["edgeType"] == json!(edge_type))
        .cloned()
        .collect()
}

fn gaps_of(body: &Value, fact_id: i64) -> Vec<String> {
    body["gaps"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .filter(|g| g["factId"] == json!(fact_id.to_string()))
        .filter_map(|g| g["field"].as_str().map(str::to_string))
        .collect()
}

fn provenance_of(body: &Value, fact_id: i64) -> Option<Value> {
    body["provenance"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .find(|p| p["factId"] == json!(fact_id.to_string()))
        .cloned()
}

/// 全部节点/边/缺口/回跳 id MUST 为字符串（ID 精度面），边类型严格三值。
fn assert_wire_contract(body: &Value) {
    for node in body["nodes"].as_array().unwrap_or(&Vec::new()) {
        assert!(node["id"].is_string(), "node id MUST 为 string: {node}");
        assert!(
            ["fact", "subject", "place", "candidate"]
                .contains(&node["kind"].as_str().unwrap_or("")),
            "node kind 非法: {node}"
        );
    }
    for edge in body["edges"].as_array().unwrap_or(&Vec::new()) {
        assert!(
            edge["source"].is_string() && edge["target"].is_string(),
            "edge 端点 MUST 为 string: {edge}"
        );
        assert!(
            ["fact", "candidate", "confirmed"].contains(&edge["edgeType"].as_str().unwrap_or("")),
            "edgeType MUST 严格为 fact|candidate|confirmed: {edge}"
        );
    }
    for gap in body["gaps"].as_array().unwrap_or(&Vec::new()) {
        assert!(
            gap["factId"].is_string() && gap["field"].is_string(),
            "gap 形状: {gap}"
        );
    }
    for prov in body["provenance"].as_array().unwrap_or(&Vec::new()) {
        assert!(
            prov["factId"].is_string(),
            "provenance factId MUST 为 string: {prov}"
        );
        assert!(
            ["complete", "incomplete"].contains(&prov["status"].as_str().unwrap_or("")),
            "provenance status 非法: {prov}"
        );
    }
}

// ── 1) 事实/候选/确认边 + 缺口 + 来源回跳 ────────────────────────────────────

#[tokio::test]
async fn chain_assembles_edge_types_gaps_and_provenance_back_jump() {
    with_run!(pool, base, async {
        let case_id = base + 900;
        let (place_ok, place_hidden) = (base + 801, base + 802);
        let (subj_ok, subj_hidden) = (base + 811, base + 812);
        let date = base + 1;
        let amount = base + 2;
        let file = base + 5;
        let (f_full, f_bare, f_hidden_anchors) = (base + 21, base + 22, base + 23);
        let (run, fr1, fr2, cand, artifact) =
            (base + 31, base + 32, base + 33, base + 34, base + 35);
        let link = base + 36;
        let cand_hidden = base + 37;

        insert_case(&pool, case_id).await;
        insert_place(&pool, place_ok, "可见场所").await;
        insert_place(&pool, place_hidden, "隐藏场所").await;
        insert_subject(&pool, subj_ok, "可见主体").await;
        insert_subject(&pool, subj_hidden, "隐藏主体").await;
        insert_scalar_date(&pool, date, "20260105").await;
        insert_scalar_amount(&pool, amount, "100").await;
        insert_fact(
            &pool,
            f_full,
            "M5-CH-F1",
            Some(date),
            Some(place_ok),
            Some(subj_ok),
            Some(amount),
        )
        .await;
        // 全缺锚事实：无时间/场所/对手方 ⇒ 三缺口，不生成无依据节点。
        insert_fact(&pool, f_bare, "M5-CH-F2", None, None, None, None).await;
        // 锚存在但对本用户隐藏 ⇒ 同样缺口（输入不完整），且 MUST NOT 泄露锚存在性。
        insert_fact(
            &pool,
            f_hidden_anchors,
            "M5-CH-F3",
            Some(date),
            Some(place_hidden),
            Some(subj_hidden),
            None,
        )
        .await;
        // 回跳链：artifact → run → fragments → candidate → fact（promoted）。
        insert_artifact(&pool, artifact, file).await;
        insert_run(&pool, run, artifact, file).await;
        insert_fragment(&pool, fr1, run, file, 1).await;
        insert_fragment(&pool, fr2, run, file, 2).await;
        insert_candidate(&pool, cand, run, file, f_full, 1, &[fr1, fr2]).await;
        // 候选指向 F2 但对本用户隐藏 ⇒ F2 的 provenance MUST 与「无候选」同形（不泄露候选缺失）。
        insert_candidate(&pool, cand_hidden, run, file, f_bare, 1, &[fr1]).await;
        // 人工确认因果边：F1 → F3。
        insert_causal_link(&pool, link, f_full, f_hidden_anchors).await;

        let (user, ua) = setup_user(&pool, &format!("inv-{base}")).await;
        grant_collection(
            &pool,
            &ua,
            &[
                "investigation_cases",
                "exchange_events",
                "exchange_places",
                "subjects",
                "causal_links",
                "candidate_facts",
                "content_fragments",
                "extraction_runs",
                "source_artifacts",
            ],
        )
        .await;
        grant_row(&pool, &ua, "investigation_cases", case_id).await;
        for id in [f_full, f_bare, f_hidden_anchors] {
            grant_row(&pool, &ua, "exchange_events", id).await;
        }
        grant_row(&pool, &ua, "exchange_places", place_ok).await;
        grant_row(&pool, &ua, "subjects", subj_ok).await;
        for id in [cand, fr1, fr2, artifact] {
            let rt = match id {
                x if x == cand => "candidate_facts",
                x if x == fr1 || x == fr2 => "content_fragments",
                _ => "source_artifacts",
            };
            grant_row(&pool, &ua, rt, id).await;
        }
        grant_row(&pool, &ua, "extraction_runs", run).await;
        grant_row(&pool, &ua, "causal_links", link).await;

        let (status, body) = call_chain(&pool, user, &format!("?caseId={case_id}")).await;
        assert_eq!(status, 200, "交易链 MUST 200: {body}");
        assert_eq!(body["view"], "transaction-chain");
        assert_eq!(body["caseId"], json!(case_id.to_string()));
        assert_wire_contract(&body);

        // 事实节点：三条可见事实全部在链上；basisStatus 默认 current。
        let facts = node_ids(&body, "fact");
        for f in [f_full, f_bare, f_hidden_anchors] {
            assert!(
                facts.contains(&f.to_string()),
                "可见事实 MUST 入链: {facts:?}"
            );
        }
        let f_full_node = body["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == json!(f_full.to_string()))
            .unwrap();
        assert_eq!(f_full_node["basisStatus"], "current");
        assert_eq!(
            f_full_node["date"],
            json!("20260105"),
            "时间锚以标量真值呈现"
        );

        // 锚节点：只有可见锚入链；隐藏锚 MUST NOT 出现（不泄露存在性）。
        assert_eq!(node_ids(&body, "place"), vec![place_ok.to_string()]);
        assert_eq!(node_ids(&body, "subject"), vec![subj_ok.to_string()]);

        // 候选节点：promoted 候选（可见者）入链且带非权威复核状态；隐藏候选不出现。
        assert_eq!(node_ids(&body, "candidate"), vec![cand.to_string()]);
        let cand_node = body["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == json!(cand.to_string()))
            .unwrap();
        assert_eq!(cand_node["reviewStatus"], "promoted");

        // 边：fact（主体→事实、事实→场所）+ candidate（候选→事实）+ confirmed（因果结论）。
        let fact_edges = edges_of_type(&body, "fact");
        assert_eq!(fact_edges.len(), 2, "fact 边 = 可见锚关系: {fact_edges:?}");
        assert!(
            fact_edges
                .iter()
                .any(|e| e["source"] == json!(subj_ok.to_string())
                    && e["target"] == json!(f_full.to_string())),
            "主体→事实 fact 边: {fact_edges:?}"
        );
        assert!(
            fact_edges
                .iter()
                .any(|e| e["source"] == json!(f_full.to_string())
                    && e["target"] == json!(place_ok.to_string())),
            "事实→场所 fact 边: {fact_edges:?}"
        );
        let cand_edges = edges_of_type(&body, "candidate");
        assert_eq!(
            cand_edges.len(),
            1,
            "candidate 边只来自候选行: {cand_edges:?}"
        );
        assert_eq!(cand_edges[0]["source"], json!(cand.to_string()));
        assert_eq!(cand_edges[0]["target"], json!(f_full.to_string()));
        let confirmed = edges_of_type(&body, "confirmed");
        assert_eq!(
            confirmed.len(),
            1,
            "confirmed 边 = 因果结论边: {confirmed:?}"
        );
        assert_eq!(confirmed[0]["source"], json!(f_full.to_string()));
        assert_eq!(confirmed[0]["target"], json!(f_hidden_anchors.to_string()));
        assert_eq!(confirmed[0]["linkId"], json!(link.to_string()));

        // 缺口：全缺锚事实 = time/place/counterparty 三缺口；隐藏锚 = 同形缺口（输入不完整）。
        assert_eq!(
            gaps_of(&body, f_bare),
            vec!["counterparty", "place", "time"],
            "全缺锚事实 MUST 三缺口且不生成无依据节点: {body}"
        );
        assert_eq!(
            gaps_of(&body, f_hidden_anchors),
            vec!["counterparty", "place"],
            "隐藏锚与缺失锚 MUST 同形（不泄露锚存在性）: {body}"
        );
        assert!(gaps_of(&body, f_full).is_empty(), "锚齐备事实无缺口");

        // 来源回跳（provenance）：F1 完整链 = candidate → run → artifact + 片段定位。
        let prov = provenance_of(&body, f_full).expect("F1 provenance MUST 存在");
        assert_eq!(prov["status"], "complete");
        assert_eq!(prov["candidateId"], json!(cand.to_string()));
        assert_eq!(prov["runId"], json!(run.to_string()));
        assert_eq!(prov["artifactId"], json!(artifact.to_string()));
        let frags: Vec<String> = prov["fragmentIds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        assert_eq!(
            frags,
            vec![fr1.to_string(), fr2.to_string()],
            "片段 id 升序"
        );
        assert_eq!(prov["mappingDecision"]["status"], "promoted");
        assert_eq!(
            prov["mappingDecision"]["decidedAt"],
            json!("2026-01-06T09:00:00Z")
        );
        assert_eq!(prov["mappingDecision"]["reviewerId"], json!("1"));
        assert_eq!(
            prov["locators"].as_array().unwrap().len(),
            2,
            "可见片段 locator 回跳"
        );

        // F3 无候选 ⇒ incomplete；F2 候选隐藏 ⇒ 同形 incomplete（不泄露候选存在）。
        let prov_bare = provenance_of(&body, f_bare).expect("F2 provenance MUST 存在");
        let prov_f3 = provenance_of(&body, f_hidden_anchors).expect("F3 provenance MUST 存在");
        assert_eq!(prov_bare["status"], "incomplete");
        assert_eq!(prov_f3["status"], "incomplete");
        // 固定键集 = factId/status/fragmentIds/locators；可选跳为 None（键缺省）。
        // 与无候选事实相比 MUST 键集相同、值相同（不泄露候选缺失）。
        let bare_shape = json!({
            "factId": prov_bare["factId"],
            "status": "incomplete",
            "fragmentIds": [],
            "locators": []
        });
        assert_eq!(
            prov_bare, bare_shape,
            "隐藏候选 MUST 与无候选同形（不泄露候选缺失）: {prov_bare}"
        );
        for absent_key in ["candidateId", "mappingDecision", "runId", "artifactId"] {
            assert!(
                prov_bare.get(absent_key).is_none(),
                "incomplete provenance MUST NOT 携带 {absent_key}（键缺省 = 无披露）"
            );
        }

        // 隐藏行反证：整链响应无任何隐藏 id / 计数字段。
        let rendered = serde_json::to_string(&body).unwrap();
        for hidden in [place_hidden, subj_hidden, cand_hidden] {
            assert!(
                !rendered.contains(&hidden.to_string()),
                "隐藏行 id {hidden} MUST NOT 出现在响应任何位置"
            );
        }
        assert!(
            body.get("hiddenCount").is_none() && body.get("counts").is_none(),
            "禁止以计数泄露隐藏记录: {body}"
        );
        assert!(
            !body["unavailable"].as_array().unwrap().is_empty(),
            "未接线面显式声明"
        );
    });
}

// ── 2) 观察筛选交集 + 隐藏行零泄露（存在 vs 不存在逐字节一致）────────────────

#[tokio::test]
async fn chain_filters_intersect_and_hidden_rows_change_nothing_byte_for_byte() {
    with_run!(pool, base, async {
        let case_id = base + 900;
        let place_ok = base + 803;
        let place_hidden = base + 804;
        let subj_ok = base + 813;
        let (date_jan, date_feb) = (base + 3, base + 4);
        let (amount_low, amount_high) = (base + 6, base + 7);
        let (f_jan, f_feb, f_hidden) = (base + 43, base + 44, base + 45);
        let f_multi = base + 51;
        let run = base + 46;
        let fr = base + 47;
        let artifact = base + 48;
        let (cand_visible, cand_hidden) = (base + 49, base + 50);
        let file = base + 8;

        insert_case(&pool, case_id).await;
        insert_case(&pool, case_id + 1).await; // 存在但不可见（无 OA/授权）
        insert_place(&pool, place_ok, "可见场所二").await;
        insert_place(&pool, place_hidden, "隐藏场所二").await;
        insert_subject(&pool, subj_ok, "可见主体二").await;
        insert_scalar_date(&pool, date_jan, "20260105").await;
        insert_scalar_date(&pool, date_feb, "20260205").await;
        insert_scalar_amount(&pool, amount_low, "100").await;
        insert_scalar_amount(&pool, amount_high, "9000").await;
        insert_fact(
            &pool,
            f_jan,
            "M5-CH-JAN",
            Some(date_jan),
            Some(place_ok),
            Some(subj_ok),
            Some(amount_low),
        )
        .await;
        insert_fact(
            &pool,
            f_feb,
            "M5-CH-FEB",
            Some(date_feb),
            Some(place_ok),
            Some(subj_ok),
            Some(amount_high),
        )
        .await;
        insert_fact(
            &pool,
            f_hidden,
            "M5-CH-HID",
            Some(date_jan),
            Some(place_hidden),
            Some(subj_ok),
            Some(amount_low),
        )
        .await;
        insert_fact_multi(
            &pool,
            f_multi,
            "M5-CH-MULTI",
            Some(date_feb),
            Some(place_ok),
            Some(subj_ok),
            &[amount_low, amount_high],
        )
        .await;
        insert_artifact(&pool, artifact, file).await;
        insert_run(&pool, run, artifact, file).await;
        insert_fragment(&pool, fr, run, file, 1).await;
        insert_candidate(&pool, cand_visible, run, file, f_jan, 1, &[fr]).await;
        insert_candidate(&pool, cand_hidden, run, file, f_feb, 1, &[fr]).await;

        let (user, ua) = setup_user(&pool, &format!("flt-{base}")).await;
        grant_collection(
            &pool,
            &ua,
            &[
                "investigation_cases",
                "exchange_events",
                "exchange_places",
                "subjects",
                "candidate_facts",
                "content_fragments",
                "extraction_runs",
                "source_artifacts",
            ],
        )
        .await;
        grant_row(&pool, &ua, "investigation_cases", case_id).await;
        grant_row(&pool, &ua, "exchange_events", f_jan).await;
        grant_row(&pool, &ua, "exchange_events", f_feb).await;
        grant_row(&pool, &ua, "exchange_events", f_multi).await;
        grant_row(&pool, &ua, "exchange_places", place_ok).await;
        grant_row(&pool, &ua, "subjects", subj_ok).await;
        grant_row(&pool, &ua, "candidate_facts", cand_visible).await;
        grant_row(&pool, &ua, "content_fragments", fr).await;
        grant_row(&pool, &ua, "extraction_runs", run).await;
        // artifact（SA-）行：**无 OA 无授权** ⇒ 对本用户隐藏（Finding 2 回归面：
        // run.meta.pipeline.artifactId 直通会把隐藏原件以 complete 披露）。
        // f_hidden / place_hidden / cand_hidden / artifact：全部对本用户隐藏。

        // (a) 无筛选基线：隐藏事实/锚/候选/原件在链上 vs 物理删除后 MUST 逐字节一致。
        let (s1, body_with_hidden) = call_chain(&pool, user, &format!("?caseId={case_id}")).await;
        assert_eq!(s1, 200, "{body_with_hidden}");
        let facts = node_ids(&body_with_hidden, "fact");
        assert!(
            facts.contains(&f_jan.to_string())
                && facts.contains(&f_feb.to_string())
                && facts.contains(&f_multi.to_string())
        );
        assert!(
            !facts.contains(&f_hidden.to_string()),
            "隐藏事实 MUST NOT 入链"
        );

        // 原件跳 MUST 过 source_artifacts 可见集：候选/运行可见但原件隐藏 ⇒
        // provenance incomplete + artifactId 键缺省（不得以 complete 披露隐藏原件）。
        let prov_jan = provenance_of(&body_with_hidden, f_jan).expect("F-JAN provenance MUST 存在");
        assert_eq!(
            prov_jan["status"], "incomplete",
            "原件隐藏 ⇒ incomplete: {prov_jan}"
        );
        assert_eq!(prov_jan["candidateId"], json!(cand_visible.to_string()));
        assert_eq!(prov_jan["runId"], json!(run.to_string()));
        assert!(
            prov_jan.get("artifactId").is_none(),
            "隐藏原件 id MUST NOT 以任何键披露: {prov_jan}"
        );

        // 物理删除全部隐藏行（事实/锚/候选/原件）后重放同一请求。
        for sql in [
            r#"DELETE FROM isahl."zc_id_even-log" WHERE id = $1"#,
            r#"DELETE FROM isahl.zc_id_event WHERE id = $1"#,
            r#"DELETE FROM isahl.zc_id_place WHERE id = $1"#,
        ] {
            for id in [f_hidden, place_hidden, cand_hidden, artifact] {
                sqlx::query(sql)
                    .bind(id)
                    .execute(&pool)
                    .await
                    .expect("删除隐藏夹具行");
            }
        }
        let (s2, body_without_hidden) =
            call_chain(&pool, user, &format!("?caseId={case_id}")).await;
        assert_eq!(s2, 200);
        assert_eq!(
            body_with_hidden, body_without_hidden,
            "隐藏行存在与否 MUST NOT 改变链响应的任何字节（零泄露）:\n有隐藏行={body_with_hidden}\n无隐藏行={body_without_hidden}"
        );

        // (b) 金额筛选：只有 2 月高金额事实入链（四段全联动，无残留）。
        let (s3, filtered) = call_chain(
            &pool,
            user,
            &format!("?caseId={case_id}&amount_min=5000&amount_max=100000"),
        )
        .await;
        assert_eq!(s3, 200, "{filtered}");
        assert_eq!(
            node_ids(&filtered, "fact"),
            vec![f_feb.to_string(), f_multi.to_string()]
        );
        let rendered = serde_json::to_string(&filtered).unwrap();
        assert!(
            !rendered.contains(&f_jan.to_string()),
            "被筛选排除的事实 MUST NOT 残留于 nodes/edges/gaps/provenance 任何段"
        );
        assert_eq!(
            filtered["filters"]["amountRange"],
            json!([5000.0, 100000.0])
        );

        // 任一步命中语义：f_multi=[100,9000]，区间 [50,200] 只命中其 100 步。
        let (s_low, low) = call_chain(
            &pool,
            user,
            &format!("?caseId={case_id}&amount_min=50&amount_max=200"),
        )
        .await;
        assert_eq!(s_low, 200, "{low}");
        assert_eq!(
            node_ids(&low, "fact"),
            vec![f_jan.to_string(), f_multi.to_string()],
            "多步事实仅其中一步落入区间也必须命中"
        );

        // (c) 时间窗：1 月只有 1 月事实。
        let (s4, january) = call_chain(
            &pool,
            user,
            &format!("?caseId={case_id}&from=2026-01-01&to=2026-01-31"),
        )
        .await;
        assert_eq!(s4, 200, "{january}");
        assert_eq!(node_ids(&january, "fact"), vec![f_jan.to_string()]);

        // (d) 主体范围：范围外主体 ⇒ 事实按交集排除（响应仍保持完整形状）。
        let (s5, empty_scope) = call_chain(
            &pool,
            user,
            &format!("?caseId={case_id}&subject_scope={}", base + 899),
        )
        .await;
        assert_eq!(s5, 200, "{empty_scope}");
        assert!(
            node_ids(&empty_scope, "fact").is_empty(),
            "范围外交集 ⇒ 零事实"
        );
        assert_eq!(
            empty_scope["filters"]["subjectScope"],
            json!([(base + 899).to_string()])
        );

        // (e) 未建模筛选项显式 400（与 observation 同口径，不静默忽略）。
        let (s6, _) = call_chain(&pool, user, &format!("?caseId={case_id}&direction=inflow")).await;
        assert_eq!(s6, 400, "direction 未建模 MUST 400");
        let (s7, _) = call_chain(&pool, user, &format!("?caseId={case_id}&account_scope=1")).await;
        assert_eq!(s7, 400, "account_scope 未接线 MUST 400");

        // (f) 不可见案件 ⇒ 404（不泄露存在性）；不存在案件 ⇒ 404。
        let (s8, _) = call_chain(&pool, user, &format!("?caseId={}", case_id + 1)).await;
        assert_eq!(s8, 404, "存在但不可见案件 MUST 404");
        let (s9, _) = call_chain(&pool, user, &format!("?caseId={}", base + 999)).await;
        assert_eq!(s9, 404, "不存在案件 MUST 404");

        // (g) POST 不是读径（显式只读动作面）：Actix 对已注册 GET 路径的非 GET 方法回 405，
        //     未注册路径才回 404；两者都表示「不可写」，断言接受这一对拒绝码。
        let (s10, _) =
            call_chain_method(&pool, user, Method::POST, &format!("?caseId={case_id}")).await;
        assert!(
            matches!(s10, 404 | 405),
            "transaction-chain MUST 只读（非 GET 被拒，实际 {s10}）"
        );
    });
}

// ── 3) 修正失效（读面）：追加版本 ⇒ 旧版本 basis-changed + 替换可见性交集 ────

#[tokio::test]
async fn chain_marks_superseded_versions_and_respects_replacement_visibility() {
    with_run!(pool, base, async {
        let case_id = base + 900;
        let date = base + 9;
        let (amount_old, amount_new) = (base + 10, base + 11);
        let (f_old, f_new) = (base + 52, base + 53);

        insert_case(&pool, case_id).await;
        insert_scalar_date(&pool, date, "20260105").await;
        insert_scalar_amount(&pool, amount_old, "100").await;
        insert_scalar_amount(&pool, amount_new, "200").await;
        // 同 code 追加版本（修正替换金额）：旧 id < 新 id。
        insert_fact(
            &pool,
            f_old,
            "M5-CH-COR",
            Some(date),
            None,
            None,
            Some(amount_old),
        )
        .await;
        insert_fact(
            &pool,
            f_new,
            "M5-CH-COR",
            Some(date),
            None,
            None,
            Some(amount_new),
        )
        .await;

        let (user, ua) = setup_user(&pool, &format!("cor-{base}")).await;
        grant_collection(
            &pool,
            &ua,
            &[
                "investigation_cases",
                "exchange_events",
                "exchange_places",
                "subjects",
            ],
        )
        .await;
        grant_row(&pool, &ua, "investigation_cases", case_id).await;
        grant_row(&pool, &ua, "exchange_events", f_old).await;
        grant_row(&pool, &ua, "exchange_events", f_new).await;

        let (s, body) = call_chain(&pool, user, &format!("?caseId={case_id}")).await;
        assert_eq!(s, 200, "{body}");
        let old_node = body["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == json!(f_old.to_string()))
            .expect("旧版本节点 MUST 在链上");
        let new_node = body["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == json!(f_new.to_string()))
            .expect("替换版本节点 MUST 在链上");
        assert_eq!(
            old_node["basisStatus"], "basis-changed",
            "同 code 追加新版本 ⇒ 旧版本 basis-changed: {old_node}"
        );
        assert_eq!(old_node["replacementId"], json!(f_new.to_string()));
        assert_eq!(
            new_node["basisStatus"], "current",
            "最新版本呈现 current: {new_node}"
        );
        assert_eq!(new_node["replacementId"], Value::Null);

        // 替换版本不可见 ⇒ 旧版本仍呈现 current（不得泄露不可见替换的存在）。
        let (user2, ua2) = setup_user(&pool, &format!("cor2-{base}")).await;
        grant_collection(
            &pool,
            &ua2,
            &[
                "investigation_cases",
                "exchange_events",
                "exchange_places",
                "subjects",
            ],
        )
        .await;
        grant_row(&pool, &ua2, "investigation_cases", case_id).await;
        grant_row(&pool, &ua2, "exchange_events", f_old).await;
        let (s2, body2) = call_chain(&pool, user2, &format!("?caseId={case_id}")).await;
        assert_eq!(s2, 200, "{body2}");
        let facts2 = node_ids(&body2, "fact");
        assert_eq!(
            facts2,
            vec![f_old.to_string()],
            "只可见旧版本 ⇒ 只有旧版本入链"
        );
        let old2 = body2["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == json!(f_old.to_string()))
            .unwrap();
        assert_eq!(
            old2["basisStatus"], "current",
            "替换不可见 ⇒ 旧版本对 viewing user 仍为 current（不泄露）"
        );
        assert_eq!(old2["replacementId"], Value::Null);
        let rendered2 = serde_json::to_string(&body2).unwrap();
        assert!(
            !rendered2.contains(&f_new.to_string()),
            "不可见替换版本 id MUST NOT 泄露: {rendered2}"
        );
    });
}

// ── 4) 案件守卫与 ID 精度（caseId 字符串承载）────────────────────────────────

#[tokio::test]
async fn chain_case_guard_and_string_ids() {
    with_run!(pool, base, async {
        let case_id = base + 900;
        insert_case(&pool, case_id).await;
        let (user, ua) = setup_user(&pool, &format!("grd-{base}")).await;
        grant_collection(&pool, &ua, &["investigation_cases", "exchange_events"]).await;
        grant_row(&pool, &ua, "investigation_cases", case_id).await;

        // 空链：案件可见但零事实 ⇒ 200 + 完整形状（不伪造节点；未截断显式 false）。
        let (s, body) = call_chain(&pool, user, &format!("?caseId={case_id}")).await;
        assert_eq!(s, 200, "{body}");
        assert_eq!(body["nodes"], json!([]));
        assert_eq!(body["edges"], json!([]));
        assert_eq!(body["gaps"], json!([]));
        assert_eq!(body["provenance"], json!([]));
        assert_eq!(body["truncated"], json!(false), "空链 MUST NOT 标记截断");

        // caseId 非数值 ⇒ 400（fail-closed，不静默当 0）。
        let (s2, _) = call_chain(&pool, user, "?caseId=not-a-number").await;
        assert_eq!(s2, 400, "caseId 非法 MUST 400");
        // 缺 caseId ⇒ 400。
        let (s3, _) = call_chain(&pool, user, "").await;
        assert_eq!(s3, 400, "缺 caseId MUST 400");
    });
}

// ── 5) 截断显式披露（Finding 3）：>500 可见事实 ⇒ truncated=true + 恰好上限节点 ──

#[tokio::test]
async fn chain_truncation_is_disclosed_not_silent() {
    with_run!(pool, base, async {
        let case_id = base + 900;
        insert_case(&pool, case_id).await;
        let (user, ua) = setup_user(&pool, &format!("cap-{base}")).await;
        grant_collection(&pool, &ua, &["investigation_cases", "exchange_events"]).await;
        grant_row(&pool, &ua, "investigation_cases", case_id).await;

        // 上限 + 1 条最小可见 canonical 事实（id 段 base+1000..，与本用例其他夹具无碰撞）。
        let total = 501_i64;
        for offset in 0..total {
            insert_fact(
                &pool,
                base + 1000 + offset,
                &format!("M5-CH-CAP{offset:04}"),
                None,
                None,
                None,
                None,
            )
            .await;
        }
        let visible_ids: Vec<i64> = (0..total).map(|o| base + 1000 + o).collect();
        for id in &visible_ids {
            grant_row(&pool, &ua, "exchange_events", *id).await;
        }

        let (s, body) = call_chain(&pool, user, &format!("?caseId={case_id}")).await;
        assert_eq!(s, 200, "响应 MUST 200（截断不是错误）");
        assert_eq!(
            body["truncated"],
            json!(true),
            "超过上限 MUST 显式披露 truncated=true（禁止静默丢事实）: {}",
            serde_json::to_string(&body["truncated"]).unwrap()
        );
        let facts = node_ids(&body, "fact");
        assert_eq!(
            facts.len(),
            alioth_service_exchange_spacetime::repositories::CHAIN_FACT_CAP as usize,
            "恰好返回上限条事实"
        );
        // 截断语义 = 按 id 升序保留前缀；被截断的第 CAP+1 条 id MUST NOT 出现在任何段。
        let first_overflow = (base + 1000 + total - 1).to_string();
        assert_eq!(
            facts.last(),
            Some(&(base + 1000 + total - 2).to_string()),
            "保留按 id 升序的前缀（最后一节点 = 第 CAP 条）"
        );
        let rendered = serde_json::to_string(&body).unwrap();
        assert!(
            !rendered.contains(&first_overflow),
            "被截断事实 MUST NOT 残留于任何段: {first_overflow}"
        );
        // 形状守卫：截断链仍是合法链（边/缺口/回跳均为已装载数据的派生）。
        assert_wire_contract(&body);
        assert_eq!(body["filters"]["subjectScope"], Value::Null);

        // 对照：低于上限的可见集 MUST truncated=false（第二调查者仅可见 1 条事实）。
        let (user2, ua2) = setup_user(&pool, &format!("cap2-{base}")).await;
        grant_collection(&pool, &ua2, &["investigation_cases", "exchange_events"]).await;
        grant_row(&pool, &ua2, "investigation_cases", case_id).await;
        grant_row(&pool, &ua2, "exchange_events", base + 1000).await;
        let (s2, body2) = call_chain(&pool, user2, &format!("?caseId={case_id}")).await;
        assert_eq!(s2, 200, "{body2}");
        assert_eq!(
            body2["truncated"],
            json!(false),
            "可见集远小于上限 ⇒ 未截断"
        );
        assert_eq!(node_ids(&body2, "fact"), vec![(base + 1000).to_string()]);
    });
}
