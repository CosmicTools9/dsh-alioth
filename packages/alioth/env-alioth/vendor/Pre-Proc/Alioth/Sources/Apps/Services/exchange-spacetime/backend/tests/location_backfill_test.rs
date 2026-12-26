//! location_backfill_test — 批量补定位（change `add-batch-location-backfill` / `EPI-P1-04`）。
//!
//! 覆盖：批次上限、未知来源、只补空场所、预演不写、阈值门控、复核批准/驳回、并发 conflict、
//! 越权/不可见运行统一 404。真实注册路由 + `common::testing` + 本 run 段清理。
//!
//! 运行行用 `LB-` 码（共享 `zc_id_oper-action_prj`）；清理只按「本 run 开始时间之后的 LB- 行」，
//! 不 TRUNCATE、不删他人运行。

use actix_web::dev::Service as _;
use actix_web::{test as httptest, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;

const SEGMENT: i64 = 20_000;
const UA_PREFIX: &str = "t7-lb-";

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_200_000_000_000_000_000 + micros * 100_000
}

async fn purge_run(pool: &PgPool, base: i64, started_at: chrono::DateTime<chrono::Utc>) {
    let hi = base + SEGMENT;
    for (sql, bounded) in [
        (
            r#"DELETE FROM isahl."zc_id_oper-action_prj"
                WHERE code >= 'LB-' AND code < 'LC' AND created_at >= $1"#,
            false,
        ),
        (
            r#"DELETE FROM isahl.zc_id_event WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl.zc_id_place WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_subj-org" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_scal-date" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 't7-lb-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 't7-lb-%'"#,
            false,
        ),
    ] {
        let mut step = ::common::testing::CleanupStep::new(sql);
        if bounded {
            step = step.id(base).id(hi);
        } else {
            step = step.timestamp(&started_at);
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
        let base = run_base();
        let started_at = chrono::Utc::now();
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
        purge_run(&pool, base, started_at).await;
        pool.close().await;
        if let Err(err) = outcome {
            if err.is_panic() {
                std::panic::resume_unwind(err.into_panic());
            }
        }
    }};
}

async fn setup_ngac(pool: &PgPool) {
    common::ngac_grants::ensure_org_resource_coverage(
        pool,
        &[
            "location_backfills".to_string(),
            "exchange_events".to_string(),
            "exchange_places".to_string(),
        ],
    )
    .await
    .expect("注册集合 OA");
    let ua: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name = 'admin' AND deleted_at IS NULL ORDER BY id LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("NGAC 种子 MUST 提供 admin UA");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, 1, $2, NOW(), 1
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_user_rr_attribute
                 WHERE fk_user = 1 AND fk_user_attribute = $2 AND deleted_at IS NULL)"#,
    )
    .bind(format!("{UA_PREFIX}admin-1-{ua}"))
    .bind(ua)
    .execute(pool)
    .await
    .expect("挂接 admin UA");
    for rt in ["location_backfills", "exchange_events", "exchange_places"] {
        common::ngac_grants::grant_rights(
            pool,
            rt,
            0,
            "admin",
            &["create", "read", "update", "delete"],
        )
        .await
        .expect("授予 admin 权利");
    }
}

async fn insert_place(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stor-plc-area"
               (id, code, notice, created_by_id, updated_by_id, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'PFB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FH' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("LB-PLACE-{id}"))
    .bind(format!("补定位场所 {id}"))
    .execute(pool)
    .await
    .expect("插入场所夹具");
}

async fn insert_subject(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_orga-non-banking-legal"
               (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
        .bind(id)
        .bind(format!("LB-SUBJ-{id}"))
        .bind(format!("补定位主体 {id}"))
        .execute(pool)
        .await
        .expect("插入主体夹具");
}

async fn insert_date(pool: &PgPool, id: i64, mark: &str) {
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

async fn insert_event(pool: &PgPool, id: i64, date_id: i64, place: Option<i64>, subject: i64) {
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
    .bind(format!("LB-EVT-{id}"))
    .bind(format!("补定位事件 {id}"))
    .bind(date_id)
    .bind(place)
    .bind(subject)
    .bind(json!([{"at": "2026-01-05T09:00:00Z", "step": 1, "label": format!("LB-EVT-{id}")}]))
    .execute(pool)
    .await
    .expect("插入事件夹具");
}

async fn call(
    pool: &PgPool,
    user: i64,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let ctx = RequestContext::with_username(user, "t7-lb@test.local", "t7-lb");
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
    let uri = format!("/service/exchange-spacetime/exchange-events/location-backfills{path}");
    let mut req = match method {
        "GET" => httptest::TestRequest::get(),
        "POST" => httptest::TestRequest::post(),
        other => panic!("unsupported method {other}"),
    };
    req = req.uri(&uri);
    if let Some(body) = body {
        req = req.set_json(&body);
    }
    let resp = httptest::call_service(&app, req.to_request()).await;
    let status = resp.status().as_u16();
    let bytes = httptest::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn event_place(pool: &PgPool, id: i64) -> Option<i64> {
    sqlx::query_scalar(r#"SELECT fk_place FROM isahl.zc_id_event WHERE id = $1"#)
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("读取事件场所")
}

fn row_status(body: &Value, event_id: i64) -> String {
    body["data"]["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|row| row["eventId"] == json!(event_id.to_string()))
        .map(|row| row["status"].as_str().unwrap_or_default().to_string())
        .unwrap_or_else(|| panic!("行 {event_id} 缺失：{body}"))
}

#[tokio::test]
async fn enforces_batch_limit_and_source_whitelist() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let too_many: Vec<String> = (0..1_001).map(|i| (base + i).to_string()).collect();
        let (status, body) = call(
            &pool,
            1,
            "POST",
            "",
            Some(json!({"eventIds": too_many, "source": "subject-nearest"})),
        )
        .await;
        assert_eq!(status, 400, "{body}");
        assert!(body.to_string().contains("BATCH_LIMIT_EXCEEDED"), "{body}");

        let (status, body) = call(
            &pool,
            1,
            "POST",
            "",
            Some(json!({"source": "raw-sql", "limit": 5})),
        )
        .await;
        assert_eq!(status, 400, "{body}");
        assert!(body.to_string().contains("UNKNOWN_SOURCE"), "{body}");
    });
}

#[tokio::test]
async fn writes_only_empty_places_and_skips_placed_rows() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let place = base + 1;
        let subject = base + 2;
        let d1 = base + 3;
        let d2 = base + 4;
        let placed = base + 11;
        let missing = base + 12;
        insert_place(&pool, place).await;
        insert_subject(&pool, subject).await;
        insert_date(&pool, d1, "20260105").await;
        insert_date(&pool, d2, "20260110").await;
        insert_event(&pool, placed, d1, Some(place), subject).await;
        insert_event(&pool, missing, d2, None, subject).await;

        let (status, body) = call(
            &pool,
            1,
            "POST",
            "",
            Some(json!({
                "eventIds": [placed.to_string(), missing.to_string()],
                "source": "subject-nearest"
            })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(row_status(&body, placed), "skipped");
        assert_eq!(row_status(&body, missing), "applied");
        assert_eq!(event_place(&pool, placed).await, Some(place));
        assert_eq!(event_place(&pool, missing).await, Some(place));
        let confidence = body["data"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["eventId"] == json!(missing.to_string()))
            .unwrap()["confidence"]
            .as_f64()
            .unwrap();
        assert!(
            (confidence - (1.0 - 5.0 / 30.0)).abs() < 1e-9,
            "{confidence}"
        );
    });
}

#[tokio::test]
async fn dry_run_and_threshold_keep_pending_review() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let place = base + 1;
        let subject = base + 2;
        let d1 = base + 3;
        let d2 = base + 4;
        let placed = base + 11;
        let missing = base + 12;
        insert_place(&pool, place).await;
        insert_subject(&pool, subject).await;
        insert_date(&pool, d1, "20260105").await;
        insert_date(&pool, d2, "20260110").await;
        insert_event(&pool, placed, d1, Some(place), subject).await;
        insert_event(&pool, missing, d2, None, subject).await;

        let (status, body) = call(
            &pool,
            1,
            "POST",
            "",
            Some(json!({
                "eventIds": [missing.to_string()],
                "source": "subject-nearest",
                "dryRun": true
            })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(row_status(&body, missing), "pending-review");
        assert_eq!(event_place(&pool, missing).await, None);

        let (status, body) = call(
            &pool,
            1,
            "POST",
            "",
            Some(json!({
                "eventIds": [missing.to_string()],
                "source": "subject-nearest",
                "threshold": 1.0
            })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(row_status(&body, missing), "pending-review");
        assert_eq!(event_place(&pool, missing).await, None);
    });
}

#[tokio::test]
async fn review_approves_only_empty_and_records_reject() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let place = base + 1;
        let subject = base + 2;
        let d1 = base + 3;
        let d2 = base + 4;
        let placed = base + 11;
        let missing = base + 12;
        let rejected = base + 13;
        insert_place(&pool, place).await;
        insert_subject(&pool, subject).await;
        insert_date(&pool, d1, "20260105").await;
        insert_date(&pool, d2, "20260110").await;
        insert_event(&pool, placed, d1, Some(place), subject).await;
        insert_event(&pool, missing, d2, None, subject).await;
        insert_event(&pool, rejected, d2, None, subject).await;

        let (status, body) = call(
            &pool,
            1,
            "POST",
            "",
            Some(json!({
                "eventIds": [missing.to_string(), rejected.to_string()],
                "source": "subject-nearest",
                "dryRun": true
            })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let run_id = body["data"]["id"].as_str().expect("run id").to_string();

        let (status, body) = call(
            &pool,
            1,
            "POST",
            &format!("/{run_id}/review"),
            Some(json!({"decisions": [
                {"eventId": missing.to_string(), "approve": true},
                {"eventId": rejected.to_string(), "approve": false}
            ]})),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(row_status(&body, missing), "applied");
        assert_eq!(row_status(&body, rejected), "rejected");
        assert_eq!(event_place(&pool, missing).await, Some(place));
        assert_eq!(event_place(&pool, rejected).await, None);
        assert_eq!(body["data"]["reviewAudit"].as_array().unwrap().len(), 2);

        let (status, body) = call(&pool, 1, "GET", &format!("/{run_id}"), None).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["data"]["summary"]["applied"], json!(1));
    });
}

#[tokio::test]
async fn concurrently_placed_row_conflicts_without_overwrite() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let place = base + 1;
        let other = base + 5;
        let subject = base + 2;
        let d1 = base + 3;
        let d2 = base + 4;
        let placed = base + 11;
        let missing = base + 12;
        insert_place(&pool, place).await;
        insert_place(&pool, other).await;
        insert_subject(&pool, subject).await;
        insert_date(&pool, d1, "20260105").await;
        insert_date(&pool, d2, "20260110").await;
        insert_event(&pool, placed, d1, Some(place), subject).await;
        insert_event(&pool, missing, d2, None, subject).await;

        let (status, body) = call(
            &pool,
            1,
            "POST",
            "",
            Some(json!({
                "eventIds": [missing.to_string()],
                "source": "subject-nearest",
                "dryRun": true
            })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let run_id = body["data"]["id"].as_str().unwrap().to_string();

        // 并发期间他人先补上（不同场所）。
        sqlx::query(r#"UPDATE isahl.zc_id_event SET fk_place = $1 WHERE id = $2"#)
            .bind(other)
            .bind(missing)
            .execute(&pool)
            .await
            .unwrap();

        let (status, body) = call(
            &pool,
            1,
            "POST",
            &format!("/{run_id}/review"),
            Some(json!({"decisions": [{"eventId": missing.to_string(), "approve": true}]})),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(row_status(&body, missing), "conflict");
        assert_eq!(event_place(&pool, missing).await, Some(other));
    });
}

#[tokio::test]
async fn invisible_run_is_not_disclosed() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let place = base + 1;
        let subject = base + 2;
        let d1 = base + 3;
        let d2 = base + 4;
        let placed = base + 11;
        let missing = base + 12;
        insert_place(&pool, place).await;
        insert_subject(&pool, subject).await;
        insert_date(&pool, d1, "20260105").await;
        insert_date(&pool, d2, "20260110").await;
        insert_event(&pool, placed, d1, Some(place), subject).await;
        insert_event(&pool, missing, d2, None, subject).await;

        let (status, body) = call(
            &pool,
            1,
            "POST",
            "",
            Some(json!({
                "eventIds": [missing.to_string()],
                "source": "subject-nearest",
                "dryRun": true
            })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let run_id = body["data"]["id"].as_str().unwrap().to_string();

        let (status, _) = call(&pool, 999_999, "GET", &format!("/{run_id}"), None).await;
        assert_eq!(status, 404, "不可见运行 MUST 404");
    });
}

#[tokio::test]
async fn invalid_review_bundle_applies_nothing() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let place = base + 1;
        let subject = base + 2;
        let d1 = base + 3;
        let d2 = base + 4;
        let placed = base + 11;
        let missing_a = base + 12;
        let missing_b = base + 13;
        insert_place(&pool, place).await;
        insert_subject(&pool, subject).await;
        insert_date(&pool, d1, "20260105").await;
        insert_date(&pool, d2, "20260110").await;
        insert_event(&pool, placed, d1, Some(place), subject).await;
        insert_event(&pool, missing_a, d2, None, subject).await;
        insert_event(&pool, missing_b, d2, None, subject).await;

        let (status, body) = call(
            &pool,
            1,
            "POST",
            "",
            Some(json!({
                "eventIds": [missing_a.to_string(), missing_b.to_string()],
                "source": "subject-nearest",
                "dryRun": true
            })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let run_id = body["data"]["id"].as_str().unwrap().to_string();

        // 一条合法 + 一条未知 ⇒ 整单拒绝，合法行不得先行回写。
        let (status, body) = call(
            &pool,
            1,
            "POST",
            &format!("/{run_id}/review"),
            Some(json!({"decisions": [
                {"eventId": missing_a.to_string(), "approve": true},
                {"eventId": (base + 999).to_string(), "approve": true}
            ]})),
        )
        .await;
        assert_eq!(status, 400, "{body}");
        assert!(body.to_string().contains("UNKNOWN_ROW"), "{body}");
        assert_eq!(event_place(&pool, missing_a).await, None);

        // 重复决策 ⇒ 400，且仍未回写。
        let (status, body) = call(
            &pool,
            1,
            "POST",
            &format!("/{run_id}/review"),
            Some(json!({"decisions": [
                {"eventId": missing_b.to_string(), "approve": true},
                {"eventId": missing_b.to_string(), "approve": false}
            ]})),
        )
        .await;
        assert_eq!(status, 400, "{body}");
        assert!(body.to_string().contains("DUPLICATE_DECISION"), "{body}");
        assert_eq!(event_place(&pool, missing_b).await, None);

        // 合法整单仍可批准。
        let (status, body) = call(
            &pool,
            1,
            "POST",
            &format!("/{run_id}/review"),
            Some(json!({"decisions": [
                {"eventId": missing_a.to_string(), "approve": true}
            ]})),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(row_status(&body, missing_a), "applied");
        assert_eq!(event_place(&pool, missing_a).await, Some(place));
    });
}
