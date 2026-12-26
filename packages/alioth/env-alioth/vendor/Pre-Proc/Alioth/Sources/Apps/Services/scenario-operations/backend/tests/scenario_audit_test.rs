//! `GET /scenario-audit` 聚合读径集成测试（仅 alioth_test）。
//!
//! 覆盖：缺参 400、未知想定 404、无授权 403（NGAC fail-closed）、六源条目形状与
//! 想定隔离（含帧引用观测去重）、逐源截断披露与 ApiResponse 信封。

use std::sync::Arc;

use common::event_bus::InMemoryEventBus;
use common::testing::connect_test_db;
use crud::AliothRepository;
use serde_json::json;
use sqlx::PgPool;

use alioth_service_scenario_operations::events::EventHub;
use alioth_service_scenario_operations::models::*;
use alioth_service_scenario_operations::register_service_routes;
use alioth_service_scenario_operations::repositories::*;

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

const USER: i64 = 1;

async fn purge(pool: &PgPool) {
    for sql in [
        r#"DELETE FROM isahl."zc_id_even-log" WHERE code = 'C4D-DEV' AND timeline->'c4d'->>'scenarioId' IN (SELECT id::text FROM isahl."zc_id_plan" WHERE code LIKE 'C4D-SCN-TEST-AUD%')"#,
        r#"DELETE FROM isahl."zc_id_even-log" WHERE code = 'C4D-RCPT' AND timeline->'c4d'->>'scenarioId' IN (SELECT id::text FROM isahl."zc_id_plan" WHERE code LIKE 'C4D-SCN-TEST-AUD%')"#,
        r#"DELETE FROM isahl."zc_id_oper-observe_prj" WHERE code LIKE 'C4D-OBS-TEST-AUD%'"#,
        r#"DELETE FROM isahl."zc_id_even-log" WHERE code LIKE 'C4D-EVT-TEST-AUD%'"#,
        r#"DELETE FROM isahl."zc_id_even-log" WHERE code LIKE 'C4D-EVT%' AND timeline->'c4d'->>'scenarioId' IN (SELECT id::text FROM isahl."zc_id_plan" WHERE code LIKE 'C4D-SCN-TEST-AUD%')"#,
        r#"DELETE FROM isahl."zc_id_plan" WHERE code LIKE 'C4D-SCN-TEST-AUD%'"#,
        r#"DELETE FROM isahl_auth.ngac_object_attribute
           WHERE resource_type IN ('observations','scenario_events') AND fk_resource <> 0
             AND NOT EXISTS (SELECT 1 FROM isahl."zc_id_oper-observe_prj" r WHERE r.id = fk_resource AND resource_type = 'observations')
             AND NOT EXISTS (SELECT 1 FROM isahl."zc_id_even-log" r WHERE r.id = fk_resource AND resource_type = 'scenario_events')"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql).expect("清理测试夹具");
    }
}

async fn create_scenario(pool: &PgPool, code: &str) -> Scenario {
    ScenarioRepository::from(pool.clone())
        .create(
            CreateScenarioRequest {
                code: Some(code.to_string()),
                name: Some(code.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("想定夹具")
}

async fn create_observation(pool: &PgPool, scenario: &Scenario, code: &str) -> Observation {
    ObservationRepository::from(pool.clone())
        .create(
            CreateObservationRequest {
                code: Some(code.to_string()),
                name: Some(code.to_string()),
                scenario_id: Some(scenario.id.to_string()),
                operator: Some(USER),
                comments: Some(format!("审计观测 {code}")),
                observed_at: Some("2026-12-25T00:00:00Z".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("观测夹具")
}

/// 挂载服务路由并在请求上注入用户上下文后调用审计读径。
/// `path_id` = 想定 id（路径段）；`query` = 追加查询串（如 limitPerSource）。
async fn call_audit_with(
    pool: &PgPool,
    user: i64,
    path_id: &str,
    query: &str,
) -> (u16, serde_json::Value) {
    use actix_web::{dev::Service as _, http::Method, test as httptest, web, App, HttpMessage};
    let ctx = common::context::RequestContext::with_username(user, "audit@test.local", "audit");
    let hub = EventHub::new(Arc::new(InMemoryEventBus::new()));
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(hub))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(register_service_routes),
    )
    .await;
    let suffix = if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    };
    let req = httptest::TestRequest::default()
        .method(Method::GET)
        .uri(&format!(
            "/service/scenario-operations/scenarios/{path_id}/audit{suffix}"
        ))
        .to_request();
    let resp = httptest::call_service(&app, req).await;
    let status = resp.status().as_u16();
    let raw = httptest::read_body(resp).await;
    let body: serde_json::Value =
        serde_json::from_slice(raw.as_ref()).unwrap_or(serde_json::Value::Null);
    (status, body)
}

#[tokio::test]
async fn audit_rejects_non_numeric_scenario_id() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    // 路径段 `{id:\d+}` 不匹配非数字 id ⇒ actix 404（无该路由形态）。
    let (status, _) = call_audit_with(&pool, USER, "not-a-number", "").await;
    assert!(status == 404, "non-numeric id => {status}");
}

#[tokio::test]
async fn audit_unknown_scenario_is_404() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let (status, body) = call_audit_with(&pool, USER, "352700000000001", "").await;
    assert_eq!(status, 404, "{body}");
    purge(&pool).await;
}

#[tokio::test]
async fn audit_fail_closed_without_grant() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-AUD-FORB").await;
    // 分层语义：想定存在性对认证用户可见（read_entity 单行读不走可见集），
    // 服务内 resolve_visible_ids("scenario_events") 门对无授权用户 fail-closed ⇒ 403，
    // 绝不返回审计条目（真实栈另有 Gateway PEP 按 scenarios:{id} read 先行裁决）。
    let (status, body) =
        call_audit_with(&pool, 9_000_000_000_000_002, &scn.id.to_string(), "").await;
    assert_eq!(status, 403, "{body}");
    assert!(
        body.get("data").is_none(),
        "未授权响应不得携带审计数据: {body}"
    );
    purge(&pool).await;
}

#[tokio::test]
async fn audit_aggregates_six_sources_with_scenario_isolation() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-AUD").await;
    let other = create_scenario(&pool, "C4D-SCN-TEST-AUD-B").await;
    let hub = EventHub::new(Arc::new(InMemoryEventBus::new()));

    // 观测两枚：A（被帧引用 → 不在 observation 源重复产出）、A2（无帧 → 独立条目）、B（隔离负控）。
    let obs_a = create_observation(&pool, &scn, "C4D-OBS-TEST-AUD-A").await;
    let _obs_a2 = create_observation(&pool, &scn, "C4D-OBS-TEST-AUD-A2").await;
    let obs_b = create_observation(&pool, &other, "C4D-OBS-TEST-AUD-B").await;

    // 帧引用 obs_a（observation.created）→ stream 一条 + observation 源去重。
    hub.emit(
        &pool,
        "observation",
        "created",
        obs_a.id,
        Some(&scn.id.to_string()),
        USER,
        Some(&format!("C4D-TEST-AUDIT-FRAME-{}", obs_a.id)),
        json!({}),
    )
    .await
    .expect("领域事件");
    // 他想定帧：不得进入本想定条目。
    hub.emit(
        &pool,
        "observation",
        "created",
        obs_b.id,
        Some(&other.id.to_string()),
        USER,
        Some(&format!("C4D-TEST-AUDIT-FRAME-B{}", obs_b.id)),
        json!({}),
    )
    .await
    .expect("他想定事件");

    // 任务 + 回执（经公开共享写径；载荷带 scenarioId，读径直查不经桥）。
    let mission = MissionRepository::from(pool.clone())
        .create(
            CreateMissionRequest {
                code: Some("C4D-MSN-TEST-AUD".into()),
                notice: Some("审计任务".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("任务夹具");
    let hub = EventHub::new(Arc::new(InMemoryEventBus::new()));
    alioth_service_scenario_operations::handlers::create_receipt_for_user(
        &pool,
        USER,
        mission.id,
        "acknowledged",
        Some("审计回执备注"),
        None,
        &hub,
    )
    .await
    .expect("回执行");

    // 想定事件（实体源）。
    ScenarioEventRepository::from(pool.clone())
        .create(
            CreateScenarioEventRequest {
                code: Some("C4D-EVT-TEST-AUD".into()),
                name: Some("审计事件".into()),
                scenario_id: Some(scn.id.to_string()),
                event_type: Some("contact".into()),
                occurred_at: Some("2026-12-25T02:00:00Z".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("想定事件夹具");

    // 当前指引（guidance 源）；时间取回执写入之后（不写死日期，避免跨日翻转）。
    let guidance_at = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    update_scenario_guidance(
        &pool,
        scn.id,
        &json!({
            "text": "审计指引正文",
            "updatedAt": guidance_at,
            "updatedBy": format!("user:{USER}"),
        }),
        USER,
    )
    .await
    .expect("指引写入");

    let (status, body) = call_audit_with(&pool, USER, &scn.id.to_string(), "").await;
    assert_eq!(status, 200, "{body}");
    let data = &body["data"];
    assert_eq!(data["scenarioId"], scn.id.to_string());
    let items = data["items"].as_array().expect("items 数组");
    assert!(!items.is_empty());

    // 想定隔离：他想定的观测行与他想定帧不得出现。
    let serialized = serde_json::to_string(items).unwrap();
    assert!(
        !serialized.contains(&obs_b.id.to_string()),
        "他想定观测泄漏进审计条目"
    );

    // 六源形状：stream = 观测帧 + 回执写径发出的 mission-receipt.created 帧（真实写径语义）。
    let source_of = |prefix: &str| -> Vec<&serde_json::Value> {
        items
            .iter()
            .filter(|item| item["id"].as_str().unwrap_or("").starts_with(prefix))
            .collect()
    };
    let stream = source_of("stream:");
    assert_eq!(stream.len(), 2, "帧条目 = {serialized}");
    let obs_frame = stream
        .iter()
        .find(|item| item["action"] == "observation.created")
        .expect("观测帧条目");
    assert_eq!(
        obs_frame["objectLabel"],
        "C4D-OBS-TEST-AUD-A C4D-OBS-TEST-AUD-A"
    );
    assert!(
        stream
            .iter()
            .any(|item| item["action"] == "mission-receipt.created"),
        "回执写径帧缺失 = {serialized}"
    );

    // observation 源：帧引用的 obs_a 去重，仅 obs_a2 独立产出。
    let observations = source_of("observation:");
    assert_eq!(observations.len(), 1, "去重后观测条目 = {serialized}");
    assert_eq!(observations[0]["objectId"], _obs_a2.id.to_string());

    // receipt / guidance / scenario-event 源。
    let receipts = source_of("receipt:");
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["action"], "receipt.acknowledged");
    assert_eq!(receipts[0]["reason"], "审计回执备注");
    assert_eq!(receipts[0]["objectLabel"], "C4D-MSN-TEST-AUD 审计任务");

    let guidance = source_of("guidance:");
    assert_eq!(guidance.len(), 1, "指引条目 = {serialized}");
    assert_eq!(guidance[0]["detail"], "审计指引正文");

    let events = source_of("scenario-event:");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["action"], "contact");

    // 时间倒序：指引（03:00）在回执（01:00）之前。
    let pos = |prefix: &str| {
        items
            .iter()
            .position(|item| item["id"].as_str().unwrap_or("").starts_with(prefix))
            .expect("条目位置")
    };
    assert!(
        pos("guidance:") < pos("receipt:"),
        "倒序失败 = {serialized}"
    );

    // stats 与 items 相符。
    assert_eq!(data["stats"]["stream"], 2);
    assert_eq!(data["stats"]["observation"], 1);
    assert_eq!(data["stats"]["receipt"], 1);
    assert_eq!(data["stats"]["guidance"], 1);
    assert_eq!(data["stats"]["scenarioEvent"], 1);
    for key in [
        "streamTruncated",
        "observationTruncated",
        "receiptTruncated",
    ] {
        assert_eq!(data["stats"][key], false, "{key}");
    }

    purge(&pool).await;
}

/// 窗口截断：limitPerSource=1 时每源只回一条且 stats 显式 truncated（诚实披露）。
#[tokio::test]
async fn audit_reports_truncation_per_source() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-AUD-T").await;
    let _a = create_observation(&pool, &scn, "C4D-OBS-TEST-AUD-T1").await;
    let _b = create_observation(&pool, &scn, "C4D-OBS-TEST-AUD-T2").await;
    let (status, body) =
        call_audit_with(&pool, USER, &scn.id.to_string(), "limitPerSource=1").await;
    assert_eq!(status, 200, "{body}");
    let data = &body["data"];
    assert_eq!(data["stats"]["observation"], 1, "{body}");
    assert_eq!(data["stats"]["observationTruncated"], true, "{body}");

    purge(&pool).await;
}
