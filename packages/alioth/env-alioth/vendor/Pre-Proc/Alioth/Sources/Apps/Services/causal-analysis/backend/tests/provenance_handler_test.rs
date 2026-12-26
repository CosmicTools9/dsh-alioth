//! provenance_handler_test — 因果图面来源回跳端点（Task 5 fix round 1；真实路由 + 真实 NGAC）。
//!
//! 回归面（review Finding 1）：`ProvenanceQuery` MUST 按 wire 契约绑定 **camel `eventIds`**
//! （service.json / 前端 service.ts 同名）——缺 serde rename 时每个真实请求被静默解成
//! None ⇒ 恒空回跳 + 200（静默死端点）。本文件经**真实注册路由**发起 camel `eventIds`
//! 请求并断言可见事实的回跳非空；负例 = eventIds 携带调用者不可见的事实 id ⇒
//! 响应零条目、不泄露存在性（防 id 探测：事实集亦过 exchange_events 可见集）。
//!
//! 纪律：`common::testing` + run 级唯一 id 段 + 串行 + 成败均只清本 run；禁止 TRUNCATE。

use actix_web::dev::Service as _;
use actix_web::{test as httptest, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;

const SEGMENT: i64 = 20_000;

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_150_000_000_000_000_000 + micros * 100_000
}

/// 只清本 run（`id ∈ [base, base + SEGMENT)` + NGAC 本 suite 前缀）；禁止 TRUNCATE。
async fn purge_run(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for (sql, bounded) in [
        (
            r#"DELETE FROM isahl.zc_id_event WHERE id >= $1 AND id < $2"#,
            true,
        ),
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
        (
            r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 'm5p-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 'm5p-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.auth_users WHERE username LIKE 'm5p-%'"#,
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

/// 非 admin 测试用户 + 专属 UA。
async fn setup_user(pool: &PgPool, username: &str) -> i64 {
    let user_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl_auth.auth_users (id, username, created_at, updated_at)
           VALUES (isahl.gen_next_zuid(), $1, NOW(), NOW()) RETURNING id"#,
    )
    .bind(username)
    .fetch_one(pool)
    .await
    .expect("建非 admin 测试用户");
    let ua = format!("m5p-ua-{username}");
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
    user_id
}

/// canonical 事实夹具（TX/FHC/↓_EP + 数组 timeline；显式 id）。
async fn insert_fact(pool: &PgPool, id: i64, code: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, timeline, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, $4,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL),
                   1)"#,
    )
    .bind(id)
    .bind(code)
    .bind(format!("回跳事实 {code}"))
    .bind(json!([{"at": "2026-01-05T09:00:00Z", "step": 1, "label": code}]))
    .execute(pool)
    .await
    .expect("插入 canonical 事实夹具");
}

/// 回跳链夹具：artifact（SA-）→ run（XR-）→ fragment（FR-）→ promoted candidate（CF-，factId 指向事实）。
async fn insert_provenance_chain(pool: &PgPool, base: i64, fact_id: i64) {
    let (artifact, run, fragment, candidate, file) =
        (base + 1, base + 2, base + 3, base + 4, base + 5);
    sqlx::query(
        r#"INSERT INTO ext_cta_source.source_artifact
               (id, code, classification, comments, file_id, source_endpoint_id, timeline, created_by_id)
           VALUES ($1, $2, 'internal', 'source_endpoint=7', $3, $4, $5, 1)"#,
    )
    .bind(artifact)
    .bind(format!("SA-M5P-{artifact}"))
    .bind(file)
    .bind(1_000_000_000_000_000_i64)
    .bind(json!([{"at": "2026-01-05T09:00:00Z", "step": 1, "label": "acquired"}]))
    .execute(pool)
    .await
    .expect("插入原件回执夹具");
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.extraction_run
               (id, code, notice, meta, created_by_id, updated_by_id)
           VALUES ($1, $2, '回跳抽取运行', $3, 1, 1)"#,
    )
    .bind(run)
    .bind(format!("XR-M5P-{run}"))
    .bind(json!({
        "pipeline": {
            "kind": "extraction-run",
            "steps": ["create", "execute", "review", "promote"],
            "artifactId": artifact.to_string(),
            "fileId": file.to_string()
        },
        "sourceKind": "artifact"
    }))
    .execute(pool)
    .await
    .expect("插入抽取运行夹具");
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.content_fragment
               (id, code, run_id, file_id, notice, body, timeline, created_by_id)
           VALUES ($1, $2, $3, $4, 'text:1', '片段文本', $5, 1)"#,
    )
    .bind(fragment)
    .bind(format!("FR-M5P-{fragment}"))
    .bind(run)
    .bind(file)
    .bind(json!({
        "kind": "extraction-fragment",
        "runId": run.to_string(),
        "locator": {"type": "text", "line": 1, "lineEnd": 1, "charStart": 0, "charEnd": 8},
        "truncated": false,
        "extractor": "line-splitter/v1",
        "extractedAt": "2026-01-06T07:00:00Z"
    }))
    .execute(pool)
    .await
    .expect("插入片段夹具");
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.candidate_fact
               (id, code, run_id, file_id, notice, summary, timeline, created_by_id)
           VALUES ($1, $2, $3, $4, '候选：交易', 'rule/v1', $5, 1)"#,
    )
    .bind(candidate)
    .bind(format!("CF-M5P-{candidate}"))
    .bind(run)
    .bind(file)
    .bind(json!({
        "kind": "candidate-fact",
        "runId": run.to_string(),
        "fragmentIds": [fragment.to_string()],
        "proposed": {"kind": "amount", "amountText": "100"},
        "confidence": 0.9,
        "reviewRequired": false,
        "reviewStatus": "promoted",
        "proposer": "rule/v1",
        "proposedAt": "2026-01-06T08:00:00Z",
        "factId": fact_id.to_string(),
        "promotedAt": "2026-01-06T09:00:00Z",
        "reviewerId": "1"
    }))
    .execute(pool)
    .await
    .expect("插入候选夹具");
}

async fn call_provenance(pool: &PgPool, user: i64, event_ids: &str) -> (u16, Value) {
    let ctx = RequestContext::with_username(user, "m5p@test.local", "m5p");
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_causal_analysis::register_service_routes),
    )
    .await;
    let uri = format!("/service/causal-analysis/causal-links/provenance?eventIds={event_ids}");
    let resp =
        httptest::call_service(&app, httptest::TestRequest::get().uri(&uri).to_request()).await;
    let status = resp.status().as_u16();
    let bytes = httptest::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// 经真实路由的 camel `eventIds` 请求：可见事实回跳非空且完整；隐藏事实 id 零泄露。
#[tokio::test]
async fn provenance_binds_camel_event_ids_and_never_leaks_hidden_facts() {
    with_run!(pool, base, async {
        let (visible, hidden) = (base + 10, base + 11);
        insert_fact(&pool, visible, "M5P-VISIBLE").await;
        insert_fact(&pool, hidden, "M5P-HIDDEN").await;
        // 回跳链挂在可见事实上（artifact/run/fragment/candidate 同段连续 id）。
        insert_provenance_chain(&pool, base + 20, visible).await;

        let user = setup_user(&pool, &format!("inv-{base}")).await;
        grant_collection(
            &pool,
            &format!("m5p-ua-inv-{base}"),
            &[
                "exchange_events",
                "candidate_facts",
                "content_fragments",
                "extraction_runs",
                "source_artifacts",
            ],
        )
        .await;
        grant_row(
            &pool,
            &format!("m5p-ua-inv-{base}"),
            "exchange_events",
            visible,
        )
        .await;
        let (artifact, run, fragment, candidate, _file) =
            (base + 21, base + 22, base + 23, base + 24, base + 25);
        grant_row(
            &pool,
            &format!("m5p-ua-inv-{base}"),
            "source_artifacts",
            artifact,
        )
        .await;
        grant_row(&pool, &format!("m5p-ua-inv-{base}"), "extraction_runs", run).await;
        grant_row(
            &pool,
            &format!("m5p-ua-inv-{base}"),
            "content_fragments",
            fragment,
        )
        .await;
        grant_row(
            &pool,
            &format!("m5p-ua-inv-{base}"),
            "candidate_facts",
            candidate,
        )
        .await;
        // hidden：无 OA 无授权 ⇒ 对本用户不可见。

        // camel `eventIds` 真实请求（Finding 1 回归面：缺 rename ⇒ 恒空 + 200）。
        let (status, body) = call_provenance(&pool, user, &format!("{visible},{hidden}")).await;
        assert_eq!(status, 200, "{body}");
        let rows = body.as_array().expect("provenance MUST 是数组");
        assert!(
            !rows.is_empty(),
            "camel eventIds MUST 绑定参数（静默空数组 = 死端点回归）: {body}"
        );
        assert_eq!(rows.len(), 1, "只有可见事实入响应: {body}");
        let row = &rows[0];
        assert_eq!(row["factId"], json!(visible.to_string()));
        assert_eq!(row["status"], "complete");
        assert_eq!(row["candidateId"], json!(candidate.to_string()));
        assert_eq!(row["runId"], json!(run.to_string()));
        assert_eq!(row["artifactId"], json!(artifact.to_string()));
        assert_eq!(row["mappingDecision"]["status"], "promoted");

        // 负例：隐藏事实 id 不泄露（无条目、id 字符串不在响应任何位置）。
        let rendered = serde_json::to_string(&body).unwrap();
        assert!(
            !rendered.contains(&hidden.to_string()),
            "不可见事实 id MUST NOT 泄露: {rendered}"
        );

        // 全隐藏 eventIds ⇒ 空数组（形状保持，不报错不泄露）。
        let (s2, body2) = call_provenance(&pool, user, &format!("{hidden}")).await;
        assert_eq!(s2, 200);
        assert_eq!(body2, json!([]), "全隐藏 ⇒ 空数组: {body2}");

        // 空 eventIds ⇒ 空数组（不发解析）。
        let (s3, body3) = call_provenance(&pool, user, "").await;
        assert_eq!(s3, 200);
        assert_eq!(body3, json!([]));
    });
}
