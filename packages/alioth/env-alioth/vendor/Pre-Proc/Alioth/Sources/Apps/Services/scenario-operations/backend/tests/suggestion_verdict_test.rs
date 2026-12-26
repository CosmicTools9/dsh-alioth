//! 资源建议裁定（F3 / MC-05 既有载体）：HTTP 集成测试（仅 alioth_test）。
//!
//! 覆盖：否决缺理由 400、批准/改派缺绑定用户 400、批准/改派同事务更新任务分派、
//! 建议 + 裁定操作 + reason 因果桥落既有载体、GET 读回新→旧、想定审计聚合 verdict 源、
//! 未知任务 404。

use std::sync::Arc;

use actix_web::http::Method;
use common::event_bus::InMemoryEventBus;
use common::testing::connect_test_db;
use crud::AliothRepository;
use serde_json::json;
use sqlx::{PgPool, Row};

use alioth_service_scenario_operations::events::EventHub;
use alioth_service_scenario_operations::models::*;
use alioth_service_scenario_operations::register_service_routes;
use alioth_service_scenario_operations::repositories::*;

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

const USER: i64 = 1;

async fn purge(pool: &PgPool) {
    for sql in [
        r#"DELETE FROM isahl.zc_id_operation_rr_reason
            WHERE ref_left IN (
              SELECT id FROM isahl."zc_id_oper-branch_decide"
               WHERE meta->'c4d'->>'missionId' IN (
                 SELECT id::text FROM isahl."zc_id_oper-action_prj" WHERE code LIKE 'C4D-MSN-TEST-SUG%'
               )
            )"#,
        r#"DELETE FROM isahl."zc_id_oper-branch_decide"
            WHERE meta->'c4d'->>'missionId' IN (
              SELECT id::text FROM isahl."zc_id_oper-action_prj" WHERE code LIKE 'C4D-MSN-TEST-SUG%'
            )"#,
        r#"DELETE FROM isahl."zc_id_msgs-op_suggestion"
            WHERE code LIKE 'C4D-SUG%'
              AND content IS NOT NULL
              AND content::jsonb->>'missionId' IN (
                SELECT id::text FROM isahl."zc_id_oper-action_prj" WHERE code LIKE 'C4D-MSN-TEST-SUG%'
              )"#,
        r#"DELETE FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-DEV'
              AND timeline->'c4d'->>'scenarioId' IN (
                SELECT id::text FROM isahl."zc_id_plan" WHERE code LIKE 'C4D-SCN-TEST-SUG%'
              )"#,
        r#"DELETE FROM isahl."zc_id_oper-action_prj" WHERE code LIKE 'C4D-MSN-TEST-SUG%'"#,
        r#"DELETE FROM isahl."zc_id_plan" WHERE code LIKE 'C4D-SCN-TEST-SUG%'"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql).expect("清理建议裁定夹具");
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

async fn create_mission(pool: &PgPool, scenario: &Scenario, code: &str) -> Mission {
    MissionRepository::from(pool.clone())
        .create(
            CreateMissionRequest {
                code: Some(code.to_string()),
                notice: Some(format!("建议裁定任务 {code}")),
                scenario_id: Some(scenario.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("任务夹具")
}

async fn call(
    pool: &PgPool,
    hub: &EventHub,
    method: Method,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    use actix_web::{dev::Service as _, test as httptest, web, App, HttpMessage};
    let ctx = common::context::RequestContext::with_username(USER, "sug@test.local", "operator");
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(hub.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(register_service_routes),
    )
    .await;
    let mut req = httptest::TestRequest::default().method(method).uri(uri);
    if let Some(payload) = body {
        req = req.set_json(payload);
    }
    let resp = httptest::call_service(&app, req.to_request()).await;
    let status = resp.status().as_u16();
    let raw = httptest::read_body(resp).await;
    let value: serde_json::Value =
        serde_json::from_slice(raw.as_ref()).unwrap_or(serde_json::Value::Null);
    (status, value)
}

async fn mission_assigned_user(pool: &PgPool, mission_id: i64) -> Option<String> {
    sqlx::query(
        r#"SELECT meta->'c4d'->>'assignedUserId' AS assigned FROM isahl."zc_id_oper-action_prj" WHERE id = $1"#,
    )
    .bind(mission_id)
    .fetch_one(pool)
    .await
    .expect("读任务分派")
    .try_get::<Option<String>, _>("assigned")
    .expect("assigned 列")
}

#[tokio::test]
async fn verdict_rejects_missing_reason_and_missing_user() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-SUG-400").await;
    let mission = create_mission(&pool, &scn, "C4D-MSN-TEST-SUG-400").await;
    let hub = EventHub::new(Arc::new(InMemoryEventBus::new()));
    let uri = format!(
        "/service/scenario-operations/missions/{}/suggestion-verdicts",
        mission.id
    );

    let (status, body) = call(
        &pool,
        &hub,
        Method::POST,
        &uri,
        Some(json!({
            "action": "reject",
            "candidateKey": "seat-commander",
            "reason": "   "
        })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert!(
        body.to_string().contains("理由"),
        "否决缺理由错误原文丢失: {body}"
    );

    let (status, body) = call(
        &pool,
        &hub,
        Method::POST,
        &uri,
        Some(json!({
            "action": "approve",
            "candidateKey": "seat-soldier"
        })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("candidateUserId"), "{body}");

    let (status, body) = call(&pool, &hub, Method::GET, &uri, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"].as_array().map(Vec::len), Some(0), "{body}");
    purge(&pool).await;
}

#[tokio::test]
async fn verdict_persists_on_existing_carriers_and_reads_back() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-SUG").await;
    let mission = create_mission(&pool, &scn, "C4D-MSN-TEST-SUG").await;
    let hub = EventHub::new(Arc::new(InMemoryEventBus::new()));
    let uri = format!(
        "/service/scenario-operations/missions/{}/suggestion-verdicts",
        mission.id
    );

    // 否决：缺理由 400 不落库；带理由 201 落建议 + 兜底叶操作 + reason 桥，不改任务分派。
    let (status, body) = call(
        &pool,
        &hub,
        Method::POST,
        &uri,
        Some(json!({
            "action": "reject",
            "candidateKey": "seat-commander",
            "candidateLabel": "Commander",
            "surface": "vehicle-commander",
            "reason": "  seat too far  ",
            "factors": [{"key":"availability","score":3,"max":3,"code":"online","tone":"ok"}],
            "totalScore": 10,
            "maxScore": 12
        })),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    let verdict = &body["data"];
    let verdict_id: i64 = verdict["id"]
        .as_str()
        .expect("string id")
        .parse()
        .expect("id 数值");
    let suggestion_id: i64 = verdict["suggestionId"]
        .as_str()
        .expect("string suggestionId")
        .parse()
        .expect("suggestion id 数值");
    assert_eq!(verdict["missionId"], mission.id.to_string());
    assert_eq!(verdict["action"], "reject");
    assert_eq!(verdict["candidateKey"], "seat-commander");
    assert_eq!(verdict["reason"], "seat too far");
    assert_eq!(verdict["actorId"], USER.to_string());
    assert_eq!(verdict["totalScore"], 10);
    assert_eq!(verdict["maxScore"], 12);
    assert!(
        verdict["createdAt"].as_str().is_some_and(|v| !v.is_empty()),
        "createdAt 缺失: {body}"
    );
    assert_eq!(
        mission_assigned_user(&pool, mission.id).await,
        None,
        "否决不得改任务分派"
    );

    // 既有载体行校验：建议在 zc_id_msgs-op_suggestion，裁定在 zc_id_oper-branch_decide，
    // ref_left=裁定操作 / ref_right=建议 落在 zc_id_operation_rr_reason。
    let suggestion_row = sqlx::query(
        r#"SELECT code, content, created_by_id FROM isahl."zc_id_msgs-op_suggestion" WHERE id = $1"#,
    )
    .bind(suggestion_id)
    .fetch_one(&pool)
    .await
    .expect("建议行");
    let suggestion_code: String = suggestion_row.get("code");
    assert!(suggestion_code.starts_with("C4D-SUG-"), "{suggestion_code}");
    let content: String = suggestion_row.get("content");
    let content_json: serde_json::Value = serde_json::from_str(&content).expect("content JSON");
    assert_eq!(content_json["missionId"], mission.id.to_string());
    assert_eq!(content_json["candidateKey"], "seat-commander");
    assert_eq!(content_json["factors"][0]["key"], "availability");

    let op_row = sqlx::query(
        r#"SELECT code, notice, comments, fk_operator, meta FROM isahl."zc_id_oper-branch_decide" WHERE id = $1"#,
    )
    .bind(verdict_id)
    .fetch_one(&pool)
    .await
    .expect("裁定操作行");
    let op_code: String = op_row.get("code");
    assert!(op_code.starts_with("C4D-BRD-"), "{op_code}");
    let notice: Option<String> = op_row.get("notice");
    assert_eq!(notice.as_deref(), Some("建议裁定·否决"));
    let comments: Option<String> = op_row.get("comments");
    assert_eq!(comments.as_deref(), Some("seat too far"));
    let operator: Option<i64> = op_row.get("fk_operator");
    assert_eq!(operator, Some(USER));
    let meta: serde_json::Value = op_row.get("meta");
    assert_eq!(meta["c4d"]["verdict"], "reject");
    assert_eq!(meta["c4d"]["missionId"], mission.id.to_string());
    assert_eq!(meta["c4d"]["suggestionId"], suggestion_id.to_string());

    let link: (i64, i64) = sqlx::query_as(
        r#"SELECT ref_left, ref_right FROM isahl.zc_id_operation_rr_reason
            WHERE ref_left = $1 AND deleted_at IS NULL"#,
    )
    .bind(verdict_id)
    .fetch_one(&pool)
    .await
    .expect("reason 桥");
    assert_eq!(link, (verdict_id, suggestion_id));

    // 改派：201 + 任务分派同事务更新。
    let (status, body) = call(
        &pool,
        &hub,
        Method::POST,
        &uri,
        Some(json!({
            "action": "reassign",
            "candidateKey": "seat-soldier",
            "candidateLabel": "Soldier A",
            "candidateUserId": "u2",
            "surface": "soldier"
        })),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["data"]["action"], "reassign");
    assert_eq!(body["data"]["candidateUserId"], "u2");
    assert_eq!(
        mission_assigned_user(&pool, mission.id).await.as_deref(),
        Some("u2")
    );

    // 批准：分派更新为 u3。
    let (status, body) = call(
        &pool,
        &hub,
        Method::POST,
        &uri,
        Some(json!({
            "action": "approve",
            "candidateKey": "seat-commander",
            "candidateUserId": "u3"
        })),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(
        mission_assigned_user(&pool, mission.id).await.as_deref(),
        Some("u3")
    );

    // GET 读回：新→旧，三条都持久化。
    let (status, body) = call(&pool, &hub, Method::GET, &uri, None).await;
    assert_eq!(status, 200, "{body}");
    let items = body["data"].as_array().expect("裁定列表");
    assert_eq!(items.len(), 3, "{body}");
    assert_eq!(items[0]["action"], "approve");
    assert_eq!(items[1]["action"], "reassign");
    assert_eq!(items[2]["action"], "reject");
    assert_eq!(items[2]["reason"], "seat too far");
    assert_eq!(items[2]["suggestionId"], suggestion_id.to_string());
    assert_eq!(
        items[2]["factors"][0]["key"], "availability",
        "factors 快照应读回: {body}"
    );

    // 想定审计聚合：verdict 源 + stats.verdict。
    let (status, body) = call(
        &pool,
        &hub,
        Method::GET,
        &format!("/service/scenario-operations/scenarios/{}/audit", scn.id),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let data = &body["data"];
    assert_eq!(data["stats"]["verdict"], 3, "{body}");
    let verdict_entries: Vec<_> = data["items"]
        .as_array()
        .expect("审计条目")
        .iter()
        .filter(|item| {
            item["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("verdict:"))
        })
        .collect();
    assert_eq!(verdict_entries.len(), 3, "{body}");
    assert!(
        verdict_entries
            .iter()
            .any(|item| item["action"] == "suggestion.reject" && item["reason"] == "seat too far"),
        "否决裁定审计条目缺失: {body}"
    );
    assert_eq!(verdict_entries[0]["objectId"], mission.id.to_string());

    purge(&pool).await;
}

#[tokio::test]
async fn verdict_unknown_mission_is_404() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    let hub = EventHub::new(Arc::new(InMemoryEventBus::new()));
    let uri = "/service/scenario-operations/missions/352700000000009/suggestion-verdicts";
    let (status, body) = call(
        &pool,
        &hub,
        Method::POST,
        uri,
        Some(json!({"action": "approve", "candidateKey": "seat-1", "candidateUserId": "u1"})),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    let (status, body) = call(&pool, &hub, Method::GET, uri, None).await;
    assert_eq!(status, 404, "{body}");
}
