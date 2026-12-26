//! scenario-operations 集成测试（仅 alioth_test）。
//!
//! 覆盖：C4D 分区 CRUD（string ID / 软删除）、异单位拒绝、同单位严格缺口、
//! 六态迁移 fail-closed、回执顺序、父链循环拒绝、想定隔离、事件幂等与 SSE 帧映射、
//! 回放导出/只读视图/篡改失败、未认证 SSE 401。

use std::sync::Arc;

use common::event_bus::InMemoryEventBus;
use common::testing::connect_test_db;
use crud::{AliothRepository, ListQuery};
use serde_json::json;
use sqlx::PgPool;

use alioth_service_scenario_operations::events::{self, EventHub};
use alioth_service_scenario_operations::models::*;
use alioth_service_scenario_operations::repositories::*;
use alioth_service_scenario_operations::{domains, loop_eval, replay};

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

const USER: i64 = 1;

async fn purge(pool: &PgPool) {
    for sql in [
        r#"DELETE FROM isahl."zc_id_even-log" WHERE code LIKE 'C4D-%TEST%' OR (code LIKE 'C4D-%' AND timeline->'c4d'->>'scenarioId' IN (SELECT id::text FROM isahl."zc_id_plan" WHERE code LIKE 'C4D-%TEST%'))"#,
        r#"DELETE FROM isahl."zc_id_event_rr_prod-obj" WHERE code LIKE 'C4D-SRC%' AND ref_left IN (SELECT id FROM isahl."zc_id_prod-conclusion" WHERE code LIKE 'C4D-INT-TEST%')"#,
        r#"DELETE FROM isahl."zc_id_prod-conclusion" WHERE code LIKE 'C4D-INT-TEST%'"#,
        r#"DELETE FROM isahl."zc_id_task-commission" WHERE code LIKE 'C4D-RCN-TEST%'"#,
        r#"DELETE FROM isahl."zc_id_prod-made" WHERE code LIKE 'C4D-%TEST%'"#,
        r#"DELETE FROM isahl."zc_id_plan" WHERE code LIKE 'C4D-%TEST%'"#,
        r#"DELETE FROM isahl."zc_id_oper-action_prj" WHERE code LIKE 'C4D-%TEST%'"#,
        r#"DELETE FROM isahl."zc_id_oper-observe_prj" WHERE code LIKE 'C4D-%TEST%'"#,
        r#"DELETE FROM isahl."zc_id_even-log" WHERE code LIKE 'C4D-%TEST%' OR (code LIKE 'C4D-%' AND timeline->'c4d'->>'scenarioId' IN (SELECT id::text FROM isahl."zc_id_plan" WHERE code LIKE 'C4D-%TEST%'))"#,
        r#"DELETE FROM isahl."zc_id_stor-data" WHERE code LIKE 'C4D-%TEST%'"#,
        r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE code = 'C4D-STS' AND ref_left IN (SELECT id FROM isahl."zc_id_prod-made" WHERE code LIKE 'C4D-TGT-TEST%' OR code LIKE 'C4D-TGT-TEST%')"#,
        r#"DELETE FROM isahl."zc_id_even-log" WHERE code = 'C4D-DEV' AND timeline->'c4d'->>'dedupeKey' LIKE 'C4D-TEST%'"#,
        r#"DELETE FROM isahl."zc_id_even-log" WHERE code = 'C4D-DEV' AND timeline->'c4d'->>'scenarioId' IN (SELECT id::text FROM isahl."zc_id_plan" WHERE code LIKE 'C4D-SCN-TEST%')"#,
        // 观测经服务写径创建会登记 NGAC 行级锚点；夹具行被上面的语句硬删后锚点成孤儿，一并清掉
        //（只清观测类型下已无对应行的，放在最后）。
        r#"DELETE FROM isahl_auth.ngac_object_attribute
           WHERE resource_type = 'observations' AND fk_resource <> 0
             AND NOT EXISTS (SELECT 1 FROM isahl."zc_id_oper-observe_prj" r WHERE r.id = fk_resource)"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql).expect("清理测试夹具");
    }
}

fn list_query() -> ListQuery {
    ListQuery {
        page: 1,
        page_size: 50,
        filter_field: None,
        filter_op: None,
        filter_value: None,
        sort_field: None,
        sort_order: None,
        search: None,
    }
}

async fn create_scenario(pool: &PgPool, code: &str, parent: Option<i64>) -> Scenario {
    ScenarioRepository::from(pool.clone())
        .create(
            CreateScenarioRequest {
                code: Some(code.to_string()),
                name: Some(code.to_string()),
                comments: None,
                progress: None,
                health: None,
                priority: None,
                parent_scenario_id: parent.map(|p| p.to_string()),
                domains: Some(json!({"L": "直接 L", "C": null})),
            },
            USER,
        )
        .await
        .expect("创建想定")
}

#[tokio::test]
async fn crud_string_ids_and_soft_delete() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;

    let scenario = create_scenario(&pool, "C4D-SCN-TEST-1", None).await;
    assert!(scenario
        .code
        .as_deref()
        .unwrap()
        .starts_with("C4D-SCN-TEST-1"));
    let json = serde_json::to_value(&scenario).unwrap();
    assert_eq!(json["id"], scenario.id.to_string(), "string ID wire");

    let repo = ScenarioRepository::from(pool.clone());
    let listed = repo.list(&list_query()).await.expect("列表");
    assert!(listed.items.iter().any(|s| s.id == scenario.id));

    let updated = repo
        .update(
            scenario.id,
            UpdateScenarioRequest {
                name: Some("改名".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("更新")
        .expect("更新返回行");
    assert_eq!(updated.name.as_deref(), Some("改名"));

    repo.delete(scenario.id, USER).await.expect("软删除");
    assert!(repo.get(scenario.id).await.expect("读径").is_none());
    purge(&pool).await;
}

#[tokio::test]
async fn hierarchy_cycle_is_rejected_and_values_inherit() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let repo = TargetRepository::from(pool.clone());

    let scn = create_scenario(&pool, "C4D-SCN-TEST-H", None).await;
    let root = repo
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-ROOT".into()),
                name: Some("root".into()),
                scenario_id: Some(scn.id.to_string()),
                domains: Some(json!({"L": "上级 L", "C": "上级 C"})),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("root target");
    let child = repo
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-CHILD".into()),
                name: Some("child".into()),
                scenario_id: Some(scn.id.to_string()),
                parent_target_id: Some(root.id.to_string()),
                domains: Some(json!({"P": "直属 P"})),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("child target");

    let resolved = domains::resolve_domains(&pool, child.id)
        .await
        .expect("继承解析");
    let l = resolved.domains.iter().find(|d| d.key == "L").unwrap();
    assert_eq!(l.value.as_deref(), Some("上级 L"));
    assert_eq!(l.provenance, "inherited");
    let p = resolved.domains.iter().find(|d| d.key == "P").unwrap();
    assert_eq!(p.provenance, "direct");
    let f = resolved.domains.iter().find(|d| d.key == "F").unwrap();
    assert_eq!(f.provenance, "missing");
    assert!(f.missing_reason.is_some());

    // 制造父链循环：root.parent = child。
    repo.update(
        root.id,
        UpdateTargetRequest {
            parent_target_id: Some(child.id.to_string()),
            ..Default::default()
        },
        USER,
    )
    .await
    .expect("更新环")
    .expect("环更新返回行");
    let err = domains::resolve_domains(&pool, child.id)
        .await
        .expect_err("循环必须拒绝");
    assert!(format!("{err}").contains("循环"), "{err}");
    purge(&pool).await;
}

#[tokio::test]
async fn loop_gap_semantics_and_invalid_units() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-L", None).await;
    let missions = MissionRepository::from(pool.clone());
    let mission = missions
        .create(
            CreateMissionRequest {
                code: Some("C4D-MSN-TEST-L".into()),
                notice: Some("m".into()),
                scenario_id: Some(scn.id.to_string()),
                mett_tc: Some(json!({
                    "enemy": "敌情叙事",
                    "civil": "民事叙事",
                })),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("mission");
    assert_eq!(
        mission.mett_tc.as_ref().and_then(|v| v["enemy"].as_str()),
        Some("敌情叙事"),
        "mettTc 必须随 mission 回读"
    );
    let exchanges = ExchangeRepository::from(pool.clone());
    let exchange = exchanges
        .create(
            CreateExchangeRequest {
                code: Some("C4D-EXC-TEST-SUPPORT".into()),
                name: Some("support".into()),
                mission_id: Some(mission.id.to_string()),
                scenario_id: Some(scn.id.to_string()),
                exchange_type: Some("support".into()),
                occurred_at: Some(chrono::Utc::now().to_rfc3339()),
                action: Some(json!([{"type": "delivery", "value": 1, "unit": "kg"}])),
                expected: Some(json!([{"type": "delivery", "value": 1, "unit": "kg"}])),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("exchange");
    ObservationRepository::from(pool.clone())
        .create(
            CreateObservationRequest {
                code: Some("C4D-OBS-TEST-G".into()),
                name: Some("obs".into()),
                scenario_id: Some(scn.id.to_string()),
                exchange_id: Some(exchange.id.to_string()),
                mission_id: Some(mission.id.to_string()),
                observed: Some(json!([{"type": "delivery", "value": 500, "unit": "g"}])),
                observed_at: Some(chrono::Utc::now().to_rfc3339()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("observation");

    let eval = loop_eval::evaluate(&pool, USER, exchange.id)
        .await
        .expect("回环重校验");
    assert_eq!(eval["status"], "broken");
    assert_eq!(eval["details"][0]["gap"], "0.5", "{eval}");

    // 不可换算单位 ⇒ 拒绝（异质不相减）。
    let bad = exchanges
        .create(
            CreateExchangeRequest {
                code: Some("C4D-EXC-TEST-BAD".into()),
                name: Some("bad".into()),
                mission_id: Some(mission.id.to_string()),
                scenario_id: Some(scn.id.to_string()),
                exchange_type: Some("support".into()),
                occurred_at: Some(chrono::Utc::now().to_rfc3339()),
                action: Some(json!([{"type": "delivery", "value": 1, "unit": "kg"}])),
                expected: Some(json!([{"type": "delivery", "value": 1, "unit": "kg"}])),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("bad exchange");
    ObservationRepository::from(pool.clone())
        .create(
            CreateObservationRequest {
                code: Some("C4D-OBS-TEST-BAD".into()),
                name: Some("bad obs".into()),
                scenario_id: Some(scn.id.to_string()),
                exchange_id: Some(bad.id.to_string()),
                observed: Some(json!([{"type": "delivery", "value": 2, "unit": "pcs"}])),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("bad observation");
    let err = loop_eval::evaluate(&pool, USER, bad.id)
        .await
        .expect_err("不可换算必须拒绝");
    assert!(format!("{err}").contains("不可换算"), "{err}");
    purge(&pool).await;
}

#[tokio::test]
async fn scenario_isolation_and_events_idempotent() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let a = create_scenario(&pool, "C4D-SCN-TEST-A", None).await;
    let b = create_scenario(&pool, "C4D-SCN-TEST-B", None).await;
    let targets = TargetRepository::from(pool.clone());
    for (code, scn) in [("C4D-TGT-TEST-A", a.id), ("C4D-TGT-TEST-B", b.id)] {
        targets
            .create(
                CreateTargetRequest {
                    code: Some(code.into()),
                    name: Some(code.into()),
                    scenario_id: Some(scn.to_string()),
                    ..Default::default()
                },
                USER,
            )
            .await
            .expect("target");
    }
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        r#"SELECT code, timeline->'c4d'->>'scenarioId' FROM isahl."zc_id_prod-made" WHERE code LIKE 'C4D-TGT-TEST-%' ORDER BY code"#,
    )
    .fetch_all(&pool)
    .await
    .expect("隔离查询");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1.as_deref(), Some(a.id.to_string().as_str()));
    assert_eq!(rows[1].1.as_deref(), Some(b.id.to_string().as_str()));

    let hub = EventHub::new(Arc::new(InMemoryEventBus::new()));
    let first = hub
        .emit(
            &pool,
            "target",
            "created",
            a.id,
            Some(&a.id.to_string()),
            USER,
            Some("C4D-TEST-DEDUPE"),
            json!({}),
        )
        .await
        .expect("发布事件");
    let second = hub
        .emit(
            &pool,
            "target",
            "created",
            a.id,
            Some(&a.id.to_string()),
            USER,
            Some("C4D-TEST-DEDUPE"),
            json!({}),
        )
        .await
        .expect("重复发布");
    assert_eq!(first, second, "相同 dedupeKey 幂等，不重复落行");
    let n: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_even-log" WHERE code = 'C4D-DEV' AND timeline->'c4d'->>'dedupeKey' = 'C4D-TEST-DEDUPE'"#,
    )
    .fetch_one(&pool)
    .await
    .expect("事件行计数");
    assert_eq!(n, 1);

    let records = events::events_after(&pool, Some(first - 1), 10, None)
        .await
        .expect("补发");
    let found = records
        .iter()
        .find(|r| r.id == first)
        .expect("事件持久可检索");
    let frame = serde_json::to_value(events::progress_event(found)).unwrap();
    assert_eq!(frame["data"]["eventId"], first.to_string());
    assert_eq!(frame["data"]["actorId"], USER.to_string());
    assert_eq!(
        frame["data"]["eventType"],
        events::event_name("target", "created")
    );
    purge(&pool).await;
}

#[tokio::test]
async fn event_correlations_write_bridge_and_resolve_refs() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-CORR", None).await;
    let events = ScenarioEventRepository::from(pool.clone());
    let target = events
        .create(
            CreateScenarioEventRequest {
                code: Some("C4D-EVT-TEST-CORR-T".into()),
                name: Some("目标事件".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("target event");
    let source = events
        .create(
            CreateScenarioEventRequest {
                code: Some("C4D-EVT-TEST-CORR-S".into()),
                name: Some("源事件".into()),
                scenario_id: Some(scn.id.to_string()),
                correlations: Some(vec![EventCorrelationInput {
                    event_id: Some(target.id),
                    category_id: None,
                    coeff_id: None,
                    period_id: None,
                }]),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("source event");
    let rows: Vec<i64> = sqlx::query_scalar(
        r#"SELECT ref_right FROM isahl."zc_id_event_rr_corr-event"
            WHERE ref_left = $1 AND deleted_at IS NULL"#,
    )
    .bind(source.id)
    .fetch_all(&pool)
    .await
    .expect("correlation bridge");
    assert_eq!(rows, vec![target.id], "相关件桥必须落行");
    let resolved = events.get(source.id).await.expect("get").expect("row");
    let refs = resolved._refs.expect("_refs");
    let correlations = refs["correlations"].as_array().expect("correlations");
    assert_eq!(correlations.len(), 1);
    assert_eq!(correlations[0]["notice"], "目标事件");
    let invalid = events
        .create(
            CreateScenarioEventRequest {
                code: Some("C4D-EVT-TEST-CORR-X".into()),
                name: Some("非法".into()),
                scenario_id: Some(scn.id.to_string()),
                correlations: Some(vec![EventCorrelationInput {
                    event_id: Some(1),
                    ..Default::default()
                }]),
                ..Default::default()
            },
            USER,
        )
        .await;
    assert!(invalid.is_err(), "相关件必须指向 C4D-EVT% 事件");
    purge(&pool).await;
}

#[tokio::test]
async fn replay_export_view_and_tamper_detection() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-R", None).await;
    TargetRepository::from(pool.clone())
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-R".into()),
                name: Some("r".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("target");

    let exported = replay::export(&pool, USER, scn.id).await.expect("导出");
    assert_eq!(
        exported["package"]["objects"]["targets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(exported["package"]["timeline"].as_array().unwrap().len(), 1);
    let replay_id: i64 = exported["replayId"].as_str().unwrap().parse().unwrap();

    let view = replay::view(&pool, replay_id).await.expect("只读视图");
    assert_eq!(view["readOnly"], true);
    assert_eq!(view["timeline"], exported["package"]["timeline"]);

    // 篡改：删除 objects → 显式失败。
    sqlx::query(
        r#"UPDATE isahl."zc_id_even-log" SET timeline = timeline #- '{c4d,package,objects}' WHERE id = $1"#,
    )
    .bind(replay_id)
    .execute(&pool)
    .await
    .expect("注入篡改");
    let err = replay::view(&pool, replay_id)
        .await
        .expect_err("篡改必须失败");
    assert!(format!("{err}").contains("缺项"), "{err}");
    purge(&pool).await;
}

#[tokio::test]
async fn mission_notice_rejects_code_like_on_create_and_update() {
    use actix_web::dev::Service as _;
    use actix_web::{http::Method, test as httptest, web, App, HttpMessage};

    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-NOTICE", None).await;
    let hub = EventHub::new(Arc::new(InMemoryEventBus::new()));
    let ctx = common::context::RequestContext::with_username(USER, "notice@test.local", "notice");
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(hub))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_scenario_operations::register_service_routes),
    )
    .await;

    // 编号/标识串作为摘要 ⇒ 拒绝
    let bad = json!({
        "code": "C4D-MSN-TEST-NOTICE",
        "notice": "MSN-5501",
        "scenarioId": scn.id.to_string(),
    });
    let req = httptest::TestRequest::default()
        .method(Method::POST)
        .uri("/service/scenario-operations/missions")
        .set_json(&bad)
        .to_request();
    let resp = httptest::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 400, "编号式 notice 必须被拒绝");

    // 人可读摘要 ⇒ 创建成功
    let good = json!({
        "code": "C4D-MSN-TEST-NOTICE",
        "notice": "前出查明丙谷地纵队",
        "scenarioId": scn.id.to_string(),
    });
    let req = httptest::TestRequest::default()
        .method(Method::POST)
        .uri("/service/scenario-operations/missions")
        .set_json(&good)
        .to_request();
    let resp = httptest::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 201);
    let body: serde_json::Value = httptest::read_body_json(resp).await;
    let id = body["id"].as_str().expect("string id").to_string();
    assert_eq!(body["notice"], "前出查明丙谷地纵队");

    // 编辑为编号串 ⇒ 拒绝
    let req = httptest::TestRequest::default()
        .method(Method::PUT)
        .uri(&format!("/service/scenario-operations/missions/{id}"))
        .set_json(json!({"notice": "C4D-MSN-1"}))
        .to_request();
    let resp = httptest::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 400, "更新为编号串必须被拒绝");

    purge(&pool).await;
}

#[tokio::test]
async fn sse_requires_authentication() {
    use actix_web::{http::Method, test as httptest, web, App};
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    let hub = EventHub::new(Arc::new(InMemoryEventBus::new()));
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(hub))
            .configure(alioth_service_scenario_operations::register_service_routes),
    )
    .await;
    let req = httptest::TestRequest::default()
        .method(Method::GET)
        .uri("/service/scenario-operations/scenario-events/stream")
        .to_request();
    let resp = httptest::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 401);
}

#[tokio::test]
async fn refs_reference_join_resolves_intel_sources() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-REF", None).await;
    let event = ScenarioEventRepository::from(pool.clone())
        .create(
            CreateScenarioEventRequest {
                code: Some("C4D-EVT-TEST-REF".into()),
                name: Some("来源事件".into()),
                scenario_id: Some(scn.id.to_string()),
                event_type: Some("track".into()),
                occurred_at: Some(chrono::Utc::now().to_rfc3339()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("来源事件");
    let product = IntelProductRepository::from(pool.clone())
        .create(
            CreateIntelProductRequest {
                code: Some("C4D-INT-TEST-REF".into()),
                name: Some("整编产品".into()),
                scenario_id: Some(scn.id.to_string()),
                product_type: Some("conclusion".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("产品");
    add_intel_source(&pool, product.id, event.id, USER)
        .await
        .expect("来源桥");

    let loaded = IntelProductRepository::from(pool.clone())
        .get(product.id)
        .await
        .expect("带 _refs 读径")
        .expect("产品存在");
    let refs = loaded._refs.clone().expect("_refs 必须由引用设施附加");
    let sources = refs["sources"].as_array().expect("sources 引用数组");
    assert_eq!(sources.len(), 1, "{refs}");
    assert_eq!(sources[0]["code"], "C4D-EVT-TEST-REF");
    let json = serde_json::to_value(&loaded).unwrap();
    assert!(!json.as_object().unwrap().contains_key("dk_scene"));
    assert!(!json.as_object().unwrap().contains_key("projection"));
    purge(&pool).await;
}

#[tokio::test]
async fn snapshot_payload_uses_even_log_carrier_not_comments() {
    use actix_web::dev::Service as _;
    use actix_web::{http::Method, test as httptest, web, App, HttpMessage};
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-SNP", None).await;
    let hub = EventHub::new(Arc::new(InMemoryEventBus::new()));
    let ctx = common::context::RequestContext::with_username(USER, "snap@test.local", "snap");
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(hub))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_scenario_operations::register_service_routes),
    )
    .await;
    let req = httptest::TestRequest::default()
        .method(Method::POST)
        .uri(&format!(
            "/service/scenario-operations/scenarios/{}/snapshots",
            scn.id
        ))
        .to_request();
    let resp = httptest::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 201);
    let body: serde_json::Value = httptest::read_body_json(resp).await;
    let snapshot_id: i64 = body["snapshotId"].as_str().unwrap().parse().unwrap();

    let (comments, url): (Option<String>, Option<String>) =
        sqlx::query_as(r#"SELECT comments, url FROM isahl."zc_id_stor-data" WHERE id = $1"#)
            .bind(snapshot_id)
            .fetch_one(&pool)
            .await
            .expect("快照行");
    assert!(!comments.unwrap_or_default().trim_start().starts_with('{'));
    let url = url.expect("url 指针");
    assert!(url.starts_with("c4d://snapshot-payload/"), "{url}");
    let payload_id: i64 = url.rsplit('/').next().unwrap().parse().unwrap();
    let payload: serde_json::Value = sqlx::query_scalar(
        r#"SELECT timeline->'c4d' FROM isahl."zc_id_even-log" WHERE id = $1 AND code = 'C4D-SNPP'"#,
    )
    .bind(payload_id)
    .fetch_one(&pool)
    .await
    .expect("载荷行");
    assert_eq!(payload["snapshotId"], snapshot_id.to_string());
    assert_eq!(payload["scenarioId"], scn.id.to_string());
    assert!(payload["counts"].is_object());
    purge(&pool).await;
}

#[tokio::test]
async fn ngac_denies_crud_write_without_grant() {
    use actix_web::{dev::Service as _, http::Method, test as httptest, web, App, HttpMessage};
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-NGAC", None).await;
    let target = TargetRepository::from(pool.clone())
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-NGAC".into()),
                name: Some("受保护目标".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("目标");
    let hub = EventHub::new(Arc::new(InMemoryEventBus::new()));
    let ctx = common::context::RequestContext::with_username(
        9_000_000_000_000_001,
        "no-rights@test.local",
        "no-rights",
    );
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(hub))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_scenario_operations::register_service_routes),
    )
    .await;
    let req = httptest::TestRequest::default()
        .method(Method::PUT)
        .uri(&format!(
            "/service/scenario-operations/targets/{}",
            target.id
        ))
        .set_json(json!({"name": "hijack"}))
        .to_request();
    let resp = httptest::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 403);
    let name: Option<String> =
        sqlx::query_scalar(r#"SELECT notice FROM isahl."zc_id_prod-made" WHERE id = $1"#)
            .bind(target.id)
            .fetch_one(&pool)
            .await
            .expect("原值");
    assert_eq!(name.as_deref(), Some("受保护目标"), "拒绝后不得部分提交");
    purge(&pool).await;
}

// ═══════════════════════ 读模型（M101 增补） ═══════════════════════════════

async fn http(
    pool: &PgPool,
    hub: &EventHub,
    method: actix_web::http::Method,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    use actix_web::{dev::Service as _, test as httptest, web, App, HttpMessage};
    let ctx = common::context::RequestContext::with_username(USER, "read@test.local", "read");
    let hub = hub.clone();
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(hub))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_scenario_operations::register_service_routes),
    )
    .await;
    let mut req = httptest::TestRequest::default().method(method).uri(uri);
    if let Some(b) = body {
        req = req.set_json(b);
    }
    let resp = httptest::call_service(&app, req.to_request()).await;
    let status = resp.status().as_u16();
    let value = httptest::read_body_json(resp).await;
    (status, value)
}

/// 带 `X-Visible-Ids` 的请求（RLS 行级可见性显式化）。
async fn http_visible(
    pool: &PgPool,
    hub: &EventHub,
    method: actix_web::http::Method,
    uri: &str,
    body: Option<serde_json::Value>,
    visible: &str,
) -> (u16, serde_json::Value) {
    use actix_web::{dev::Service as _, test as httptest, web, App, HttpMessage};
    let ctx = common::context::RequestContext::with_username(USER, "read@test.local", "read");
    let hub = hub.clone();
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(hub))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_scenario_operations::register_service_routes),
    )
    .await;
    let mut req = httptest::TestRequest::default()
        .method(method)
        .uri(uri)
        .insert_header(("X-Visible-Ids", visible.to_string()));
    if let Some(b) = body {
        req = req.set_json(b);
    }
    let resp = httptest::call_service(&app, req.to_request()).await;
    let status = resp.status().as_u16();
    let value = httptest::read_body_json(resp).await;
    (status, value)
}

fn hub() -> EventHub {
    EventHub::new(Arc::new(InMemoryEventBus::new()))
}

/// 只要状态码（响应体不保证是 JSON：载荷超限时 `Json` 提取器以 413 空体拒绝）。
async fn http_status(
    pool: &PgPool,
    hub: &EventHub,
    method: actix_web::http::Method,
    uri: &str,
    body: Option<serde_json::Value>,
) -> u16 {
    use actix_web::{dev::Service as _, test as httptest, web, App, HttpMessage};
    let ctx = common::context::RequestContext::with_username(USER, "read@test.local", "read");
    let hub = hub.clone();
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(hub))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_scenario_operations::register_service_routes),
    )
    .await;
    let mut req = httptest::TestRequest::default().method(method).uri(uri);
    if let Some(b) = body {
        req = req.set_json(b);
    }
    httptest::call_service(&app, req.to_request())
        .await
        .status()
        .as_u16()
}

#[tokio::test]
async fn target_status_read_model_filter_and_sort() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-TS", None).await;
    let repo = TargetRepository::from(pool.clone());
    let mk = |code: &'static str, occurred: &'static str| {
        let repo = repo.clone();
        let scn = scn.id.to_string();
        async move {
            repo.create(
                CreateTargetRequest {
                    code: Some(code.into()),
                    name: Some(code.into()),
                    scenario_id: Some(scn),
                    occurred_at: Some(occurred.into()),
                    ..Default::default()
                },
                USER,
            )
            .await
            .expect("target")
        }
    };
    let old = mk("C4D-TGT-TEST-OLD", "2026-01-01T00:00:00+00:00").await;
    let new = mk("C4D-TGT-TEST-NEW", "2026-06-01T00:00:00+00:00").await;
    // `alioth_test` 的 prod-made 状态字典可能未随模型种子落地；测试自补目标态。
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stus-prod-made"
               (id, code, notice, flag, enable, created_by_id, updated_by_id)
           SELECT (999::bigint << 48) + 1, 'ps-completed', '已完成', 'end'::isahl.status_flag, true, 1, 1
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl."zc_id_stus-prod-made"
                 WHERE code = 'ps-completed' AND deleted_at IS NULL
            )"#,
    )
    .execute(&pool)
    .await
    .expect("seed ps-completed");
    let status_id: i64 = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_stus-prod-made" WHERE code = 'ps-completed' AND deleted_at IS NULL LIMIT 1"#,
    )
    .fetch_one(&pool)
    .await
    .expect("prod-made 状态字典");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status" (code, ref_left, ref_right) VALUES ('C4D-STS', $1, $2)"#,
    )
    .bind(new.id)
    .bind(status_id)
    .execute(&pool)
    .await
    .expect("状态桥");

    let h = hub();
    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/targets?scenarioId={}&status=ps-completed",
            scn.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["data"]["total"], 1, "{body}");
    assert_eq!(body["data"]["items"][0]["id"], new.id.to_string());
    assert_eq!(body["data"]["items"][0]["status"], "ps-completed");
    assert_eq!(body["data"]["items"][0]["statusResolved"], true);

    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!("/service/scenario-operations/targets?scenarioId={}", scn.id),
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(body["data"]["items"][0]["id"], new.id.to_string());
    assert_eq!(body["data"]["items"][1]["id"], old.id.to_string());
    purge(&pool).await;
}

#[tokio::test]
async fn typed_lists_scenario_filter_and_occurred_desc() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let a = create_scenario(&pool, "C4D-SCN-TEST-LA", None).await;
    let b = create_scenario(&pool, "C4D-SCN-TEST-LB", None).await;
    let events = ScenarioEventRepository::from(pool.clone());
    let mk_event = |code: &'static str, scn: i64, occurred: &'static str| {
        let events = events.clone();
        async move {
            events
                .create(
                    CreateScenarioEventRequest {
                        code: Some(code.into()),
                        name: Some(code.into()),
                        scenario_id: Some(scn.to_string()),
                        event_type: Some("track".into()),
                        occurred_at: Some(occurred.into()),
                        ..Default::default()
                    },
                    USER,
                )
                .await
                .expect("event")
        }
    };
    let e1 = mk_event("C4D-EVT-TEST-L1", a.id, "2026-02-01T00:00:00+00:00").await;
    let e2 = mk_event("C4D-EVT-TEST-L2", a.id, "2026-05-01T00:00:00+00:00").await;
    let _ = mk_event("C4D-EVT-TEST-L3", b.id, "2026-07-01T00:00:00+00:00").await;

    let missions = MissionRepository::from(pool.clone());
    let mission = missions
        .create(
            CreateMissionRequest {
                code: Some("C4D-MSN-TEST-L1".into()),
                notice: Some("m1".into()),
                scenario_id: Some(a.id.to_string()),
                occurred_at: Some("2026-03-01T00:00:00+00:00".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("mission");
    let product = IntelProductRepository::from(pool.clone())
        .create(
            CreateIntelProductRequest {
                code: Some("C4D-INT-TEST-L1".into()),
                name: Some("p1".into()),
                scenario_id: Some(a.id.to_string()),
                occurred_at: Some("2026-04-01T00:00:00+00:00".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("product");
    let exchange = ExchangeRepository::from(pool.clone())
        .create(
            CreateExchangeRequest {
                code: Some("C4D-EXC-TEST-L1".into()),
                name: Some("x1".into()),
                scenario_id: Some(a.id.to_string()),
                exchange_type: Some("fire".into()),
                occurred_at: Some("2026-04-15T00:00:00+00:00".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("exchange");

    let h = hub();
    let cases = [
        ("scenario-events", a.id, vec![e2.id, e1.id]),
        ("missions", a.id, vec![mission.id]),
        ("intel-products", a.id, vec![product.id]),
        ("exchanges", a.id, vec![exchange.id]),
    ];
    for (path, scn, expected) in cases {
        let (st, body) = http(
            &pool,
            &h,
            Method::GET,
            &format!("/service/scenario-operations/{path}?scenarioId={scn}"),
            None,
        )
        .await;
        assert_eq!(st, 200, "{path}: {body}");
        let ids: Vec<String> = body["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_string())
            .collect();
        let expected: Vec<String> = expected.iter().map(|i| i.to_string()).collect();
        assert_eq!(ids, expected, "{path}");
        if path == "intel-products" {
            assert_eq!(
                body["data"]["items"][0]["occurredAt"],
                "2026-04-01T00:00:00+00:00"
            );
            assert!(body["data"]["items"][0]["timeline"].is_object());
        }
    }
    // B 想定不得混入 A 的列表。
    let (_, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/scenario-events?scenarioId={}",
            b.id
        ),
        None,
    )
    .await;
    assert_eq!(body["data"]["total"], 1);
    purge(&pool).await;
}

#[tokio::test]
async fn intel_sources_endpoint_returns_summaries() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-SRC", None).await;
    let event = ScenarioEventRepository::from(pool.clone())
        .create(
            CreateScenarioEventRequest {
                code: Some("C4D-EVT-TEST-SRC".into()),
                name: Some("来源事件".into()),
                scenario_id: Some(scn.id.to_string()),
                event_type: Some("track".into()),
                occurred_at: Some("2026-03-03T03:03:03+00:00".into()),
                detail: Some(json!({"confidence": {"level": "high", "score": 0.9}})),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("event");
    let product = IntelProductRepository::from(pool.clone())
        .create(
            CreateIntelProductRequest {
                code: Some("C4D-INT-TEST-SRC".into()),
                name: Some("产品".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("product");
    add_intel_source(&pool, product.id, event.id, USER)
        .await
        .expect("bridge");
    let h = hub();
    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/intel-products/{}/sources",
            product.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let items = body["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], event.id.to_string());
    assert_eq!(items[0]["code"], "C4D-EVT-TEST-SRC");
    assert_eq!(items[0]["occurredAt"], "2026-03-03T03:03:03+00:00");
    assert_eq!(items[0]["confidence"]["level"], "high");
    purge(&pool).await;
}

#[tokio::test]
async fn exchange_loop_status_batch_read() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-LS", None).await;
    let exchange = ExchangeRepository::from(pool.clone())
        .create(
            CreateExchangeRequest {
                code: Some("C4D-EXC-TEST-LS".into()),
                name: Some("support".into()),
                scenario_id: Some(scn.id.to_string()),
                exchange_type: Some("support".into()),
                occurred_at: Some(chrono::Utc::now().to_rfc3339()),
                action: Some(json!([{"type": "delivery", "value": 1, "unit": "kg"}])),
                expected: Some(json!([{"type": "delivery", "value": 1, "unit": "kg"}])),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("exchange");
    ObservationRepository::from(pool.clone())
        .create(
            CreateObservationRequest {
                code: Some("C4D-OBS-TEST-LS".into()),
                name: Some("obs".into()),
                scenario_id: Some(scn.id.to_string()),
                exchange_id: Some(exchange.id.to_string()),
                observed: Some(json!([{"type": "delivery", "value": 500, "unit": "g"}])),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("observation");
    loop_eval::evaluate(&pool, USER, exchange.id)
        .await
        .expect("重校验");
    let h = hub();
    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/exchanges/loop-status?ids={},999999999",
            exchange.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let items = body["data"].as_array().unwrap();
    assert_eq!(items[0]["exchangeId"], exchange.id.to_string());
    assert_eq!(items[0]["status"], "broken");
    assert_eq!(items[0]["details"][0]["gap"], "0.5");
    assert_eq!(items[1]["status"], "not_evaluated");
    purge(&pool).await;
}

#[tokio::test]
async fn observation_and_recon_handoff_read_model() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    // sensor 引用必须落在 C4D-SEN% 分区（typed 载体校验）。
    let sensor: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_devi-sensor"
               (code, notice, dk_scene, dk_factor, dk_function)
           VALUES ('C4D-SEN-TEST-RM', 'handoff',
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'CA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FBD' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EX' AND deleted_at IS NULL))
           RETURNING id"#,
    )
    .fetch_one(&pool)
    .await
    .expect("sensor 夹具");
    let scn = create_scenario(&pool, "C4D-SCN-TEST-OBS", None).await;
    let obs = ObservationRepository::from(pool.clone())
        .create(
            CreateObservationRequest {
                code: Some("C4D-OBS-TEST-RM".into()),
                name: Some("观测".into()),
                scenario_id: Some(scn.id.to_string()),
                sensor_id: Some(sensor.to_string()),
                observed_at: Some("2026-04-04T04:04:04+00:00".into()),
                observed: Some(json!([{"type": "detection", "value": 1, "unit": "pcs"}])),
                quality: Some(json!({"completeness": "partial", "score": 0.7})),
                track: Some(json!([{"at": "2026-04-04T04:04:04+00:00", "lat": 1.0, "lon": 2.0}])),
                interruption: Some(json!({"interrupted": true, "reason": "sensor-offline", "from": "2026-04-04T04:10:00+00:00", "to": "2026-04-04T04:20:00+00:00"})),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("observation");
    let loaded = ObservationRepository::from(pool.clone())
        .get(obs.id)
        .await
        .expect("read")
        .expect("exists");
    assert_eq!(
        loaded.sensor_id.as_deref(),
        Some(sensor.to_string().as_str())
    );
    assert_eq!(loaded.quality.as_ref().unwrap()["score"], 0.7);
    assert_eq!(loaded.track.as_ref().unwrap().as_array().unwrap().len(), 1);
    assert_eq!(
        loaded.interruption.as_ref().unwrap()["reason"],
        "sensor-offline"
    );

    let task = ReconTaskRepository::from(pool.clone())
        .create(
            CreateReconTaskRequest {
                code: Some("C4D-RCN-TEST-RM".into()),
                name: Some("侦察任务".into()),
                scenario_id: Some(scn.id.to_string()),
                sensor_id: Some(sensor.to_string()),
                authorization_basis: Some("SIM-AUTH".into()),
                period_start: Some("2026-04-04T00:00:00+00:00".into()),
                period_end: Some("2026-04-04T06:00:00+00:00".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("task");
    // 报告创建前置：任务须已授权/执行中。
    sqlx::query(
        r#"UPDATE isahl."zc_id_task-commission"
              SET timeline = jsonb_set(COALESCE(timeline, '{}'::jsonb), '{c4d,status}', to_jsonb('recon-approved'::text), true)
            WHERE id = $1"#,
    )
    .bind(task.id)
    .execute(&pool)
    .await
    .expect("注入授权状态");
    let h = hub();
    let (st, body) = http(
        &pool,
        &h,
        Method::POST,
        &format!(
            "/service/scenario-operations/recon-tasks/{}/reports",
            task.id
        ),
        Some(json!({
            "reportType": "raw",
            "observationId": obs.id.to_string(),
            "occurredAt": "2026-04-04T05:00:00+00:00"
        })),
    )
    .await;
    assert_eq!(st, 201, "{body}");
    let report_id = body["id"].as_str().unwrap().to_string();
    let reloaded = ReconTaskRepository::from(pool.clone())
        .get(task.id)
        .await
        .expect("read task")
        .expect("exists");
    assert_eq!(
        reloaded.latest_report_id.as_deref(),
        Some(report_id.as_str())
    );
    assert_eq!(
        reloaded.latest_observation_id.as_deref(),
        Some(obs.id.to_string().as_str())
    );
    assert_eq!(reloaded.report_count, 1);
    assert_eq!(
        reloaded.period_start.as_deref(),
        Some("2026-04-04T00:00:00+00:00")
    );
    sqlx::query(r#"DELETE FROM isahl."zc_id_devi-sensor" WHERE code = 'C4D-SEN-TEST-RM'"#)
        .execute(&pool)
        .await
        .ok();
    purge(&pool).await;
}

#[tokio::test]
async fn observations_exchange_filter_and_rls() {
    use actix_web::{dev::Service as _, http::Method, test as httptest, web, App, HttpMessage};
    async fn get_obs(
        pool: &PgPool,
        hub: &EventHub,
        uri: &str,
        visible: Option<String>,
    ) -> serde_json::Value {
        let ctx = common::context::RequestContext::with_username(USER, "obs@test.local", "obs");
        let app = httptest::init_service(
            App::new()
                .app_data(web::Data::new(pool.clone()))
                .app_data(web::Data::new(hub.clone()))
                .wrap_fn(move |req, srv| {
                    req.extensions_mut().insert(ctx.clone());
                    srv.call(req)
                })
                .configure(alioth_service_scenario_operations::register_service_routes),
        )
        .await;
        let mut req = httptest::TestRequest::default()
            .method(Method::GET)
            .uri(uri);
        if let Some(v) = visible {
            req = req.insert_header(("X-Visible-Ids", v));
        }
        let resp = httptest::call_service(&app, req.to_request()).await;
        assert_eq!(resp.status().as_u16(), 200);
        httptest::read_body_json(resp).await
    }

    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-OF", None).await;
    let ex1 = ExchangeRepository::from(pool.clone())
        .create(
            CreateExchangeRequest {
                code: Some("C4D-EXC-TEST-OF1".into()),
                name: Some("x1".into()),
                scenario_id: Some(scn.id.to_string()),
                exchange_type: Some("fire".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("exchange1");
    let ex2 = ExchangeRepository::from(pool.clone())
        .create(
            CreateExchangeRequest {
                code: Some("C4D-EXC-TEST-OF2".into()),
                name: Some("x2".into()),
                scenario_id: Some(scn.id.to_string()),
                exchange_type: Some("fire".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("exchange2");
    let obs_repo = ObservationRepository::from(pool.clone());
    let mk = |code: &'static str, exchange: i64, at: &'static str| {
        let repo = obs_repo.clone();
        let scn = scn.id.to_string();
        async move {
            repo.create(
                CreateObservationRequest {
                    code: Some(code.into()),
                    name: Some(code.into()),
                    scenario_id: Some(scn),
                    exchange_id: Some(exchange.to_string()),
                    observed_at: Some(at.into()),
                    observed: Some(json!([{"type": "bda", "value": 1, "unit": "pcs"}])),
                    ..Default::default()
                },
                USER,
            )
            .await
            .expect("observation")
        }
    };
    let early = mk("C4D-OBS-TEST-OFE", ex1.id, "2026-01-01T00:00:00+00:00").await;
    let late = mk("C4D-OBS-TEST-OFL", ex1.id, "2026-02-01T00:00:00+00:00").await;
    let _other = mk("C4D-OBS-TEST-OF2", ex2.id, "2026-03-01T00:00:00+00:00").await;

    let h = hub();
    let uri = format!(
        "/service/scenario-operations/observations?exchangeId={}",
        ex1.id
    );
    let body = get_obs(&pool, &h, &uri, None).await;
    assert_eq!(body["data"]["total"], 2, "{body}");
    assert_eq!(body["data"]["items"][0]["id"], late.id.to_string());
    assert_eq!(body["data"]["items"][1]["id"], early.id.to_string());

    // RLS：显式空可见集 ⇒ 0 行；单行可见集 ⇒ 仅该行。
    let body = get_obs(&pool, &h, &uri, Some("none".into())).await;
    assert_eq!(body["data"]["total"], 0, "{body}");
    let body = get_obs(&pool, &h, &uri, Some(early.id.to_string())).await;
    assert_eq!(body["data"]["total"], 1, "{body}");
    assert_eq!(body["data"]["items"][0]["id"], early.id.to_string());
    purge(&pool).await;
}

#[tokio::test]
async fn axis_codes_exposed_and_filtered() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-AX", None).await;
    let target = TargetRepository::from(pool.clone())
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-AX".into()),
                name: Some("轴目标".into()),
                scenario_id: Some(scn.id.to_string()),
                occurred_at: Some("2026-01-01T00:00:00+00:00".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("target");
    assert_eq!(target.scene_code.as_deref(), Some("CA"));
    assert_eq!(target.factor_code.as_deref(), Some("FBD"));
    assert_eq!(target.function_code.as_deref(), Some("↓_EX"));

    let event = ScenarioEventRepository::from(pool.clone())
        .create(
            CreateScenarioEventRequest {
                code: Some("C4D-EVT-TEST-AX".into()),
                name: Some("轴事件".into()),
                scenario_id: Some(scn.id.to_string()),
                event_type: Some("track".into()),
                occurred_at: Some("2026-01-02T00:00:00+00:00".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("event");
    assert_eq!(event.scene_code.as_deref(), Some("CA"));
    assert_eq!(event.factor_code.as_deref(), Some("FBD"));
    assert_eq!(event.function_code.as_deref(), Some("↓_EX"));

    let h = hub();
    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/targets?scenarioId={}&scene=CA&factor=FBD&function=%E2%86%93_EX",
            scn.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["data"]["total"], 1, "{body}");
    assert_eq!(body["data"]["items"][0]["sceneCode"], "CA");
    assert_eq!(body["data"]["items"][0]["factorCode"], "FBD");
    assert_eq!(body["data"]["items"][0]["functionCode"], "↓_EX");

    let (_, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/targets?scenarioId={}&scene=TX",
            scn.id
        ),
        None,
    )
    .await;
    assert_eq!(body["data"]["total"], 0, "{body}");

    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/scenario-events?scenarioId={}&scene=CA&factor=FBD",
            scn.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["data"]["total"], 1, "{body}");
    assert_eq!(body["data"]["items"][0]["sceneCode"], "CA");
    let (_, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/scenario-events?scenarioId={}&factor=FHZ",
            scn.id
        ),
        None,
    )
    .await;
    assert_eq!(body["data"]["total"], 0, "{body}");
    purge(&pool).await;
}

#[tokio::test]
async fn snapshot_diff_typed_shape() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-SD", None).await;
    let targets = TargetRepository::from(pool.clone());
    let a = targets
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-SDA".into()),
                name: Some("A".into()),
                scenario_id: Some(scn.id.to_string()),
                occurred_at: Some("2026-01-01T00:00:00+00:00".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("target A");
    let h = hub();
    let (st, first) = http(
        &pool,
        &h,
        Method::POST,
        &format!(
            "/service/scenario-operations/scenarios/{}/snapshots",
            scn.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 201, "{first}");
    let snap1: i64 = first["snapshotId"].as_str().unwrap().parse().unwrap();
    let b = targets
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-SDB".into()),
                name: Some("B".into()),
                scenario_id: Some(scn.id.to_string()),
                occurred_at: Some("2026-02-01T00:00:00+00:00".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("target B");
    let (st, second) = http(
        &pool,
        &h,
        Method::POST,
        &format!(
            "/service/scenario-operations/scenarios/{}/snapshots",
            scn.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 201, "{second}");
    let snap2: i64 = second["snapshotId"].as_str().unwrap().parse().unwrap();

    let (st, diff) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/scenarios/{}/snapshot-diff?from={snap1}&to={snap2}",
            scn.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{diff}");
    assert_eq!(diff["scenarioId"], scn.id.to_string());
    assert_eq!(diff["from"]["snapshotId"], snap1.to_string());
    assert_eq!(diff["to"]["snapshotId"], snap2.to_string());
    assert!(diff["counts"]["targets"]["from"].as_i64().unwrap() >= 1);
    let added = diff["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["objectId"].as_str().and_then(|s| s.parse::<i64>().ok()) == Some(b.id))
        .expect("新增目标出现在 changes");
    assert_eq!(added["objectType"], "target");
    assert_eq!(added["field"], "presence");
    assert_eq!(added["from"], false);
    assert_eq!(added["to"], true);
    assert_eq!(diff["counts"]["targets"]["delta"], 1);
    assert_eq!(diff["counts"]["events"]["delta"], 0);
    assert!(
        diff.get("differences").is_none(),
        "不得返回任意 JSON 差异串"
    );
    let _ = a;
    purge(&pool).await;
}

// ═══════════════════ K-effect typed 评估（M109） ═══════════════════════════

#[tokio::test]
async fn assessment_writes_typed_effect_chain() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;

    let scn = create_scenario(&pool, "C4D-SCN-TEST-EFF", None).await;
    let target = TargetRepository::from(pool.clone())
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-EFF".into()),
                name: Some("毁伤目标".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("target");
    let mission = MissionRepository::from(pool.clone())
        .create(
            CreateMissionRequest {
                code: Some("C4D-MSN-TEST-EFF".into()),
                notice: Some("打击任务".into()),
                scenario_id: Some(scn.id.to_string()),
                target_id: Some(target.id.to_string()),
                operator: Some(USER),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("mission");
    let exchange = ExchangeRepository::from(pool.clone())
        .create(
            CreateExchangeRequest {
                code: Some("C4D-EXC-TEST-EFF".into()),
                name: Some("火力交换".into()),
                mission_id: Some(mission.id.to_string()),
                scenario_id: Some(scn.id.to_string()),
                exchange_type: Some("fire".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("exchange");
    let observation = ObservationRepository::from(pool.clone())
        .create(
            CreateObservationRequest {
                code: Some("C4D-OBS-TEST-EFF".into()),
                name: Some("效果观测".into()),
                scenario_id: Some(scn.id.to_string()),
                exchange_id: Some(exchange.id.to_string()),
                mission_id: Some(mission.id.to_string()),
                // 与 mission.operator 不同，用于断言 damage 事件的 subject 优先级。
                operator: Some(2),
                period: Some(7),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("observation");

    let pcs: i64 = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_unit-container" WHERE code = 'pcs' AND deleted_at IS NULL LIMIT 1"#,
    )
    .fetch_one(&pool)
    .await
    .expect("pcs 单位");
    // 单位域按真实行归属校验，不依赖模型表码（表码随模型同步变化）。

    let h = hub();
    let (st, body) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/assessments",
        Some(json!({
            "observationId": observation.id.to_string(),
            "conclusion": "closed-loop",
            "scenarioId": scn.id.to_string(),
            "missionId": mission.id.to_string(),
            "exchangeId": exchange.id.to_string(),
            "effects": [
                {"effect": "damage", "value": "2", "unitId": pcs.to_string(), "uncertainty": "0.1"},
                {"effect": "readiness", "value": "0.75"}
            ]
        })),
    )
    .await;
    assert_eq!(st, 201, "{body}");

    let eff_id: i64 = body["effectEvaluationId"]
        .as_str()
        .expect("effectEvaluationId")
        .parse()
        .expect("effect id");
    let effects = body["effects"].as_array().expect("effects 摘要");
    assert_eq!(effects.len(), 2);
    let dmg_effect_id: i64 = effects[0]["id"].as_str().unwrap().parse().unwrap();
    let ready_effect_id: i64 = effects[1]["id"].as_str().unwrap().parse().unwrap();
    let dmg_event_id: i64 = body["damageEventId"]
        .as_str()
        .expect("damageEventId")
        .parse()
        .unwrap();

    // effectEvaluate 行：C4D-EFF code + typed meta。
    let (code, meta): (String, serde_json::Value) = sqlx::query_as(
        r#"SELECT code, meta FROM isahl."zc_id_oper-effect_evaluate" WHERE id = $1"#,
    )
    .bind(eff_id)
    .fetch_one(&pool)
    .await
    .expect("effectEvaluate 行");
    assert!(code.starts_with("C4D-EFF-"), "{code}");
    assert_eq!(meta["c4d"]["conclusion"], "closed-loop");
    assert_eq!(meta["c4d"]["observationId"], observation.id.to_string());
    assert_eq!(meta["c4d"]["effectIds"].as_array().unwrap().len(), 2);
    assert_eq!(meta["c4d"]["damageEventId"], dmg_event_id.to_string());

    // 效果叶：damage 带单位，readiness 无单位。
    let (mark, unit, effect_code): (
        Option<rust_decimal::Decimal>,
        Option<i64>,
        String,
    ) = sqlx::query_as(
        r#"SELECT mark, sk_unit, code FROM isahl."zc_id_scal-oper_effect-damage" WHERE id = $1"#,
    )
    .bind(dmg_effect_id)
    .fetch_one(&pool)
    .await
    .expect("damage 叶");
    assert!(
        effect_code.starts_with("C4D-EVD-"),
        "scenario effect leaf MUST use C4D- isolation prefix: {effect_code}"
    );
    assert_eq!(
        mark.map(|v| v.normalize().to_string()).as_deref(),
        Some("2")
    );
    assert_eq!(unit, Some(pcs));
    let (ready, ready_code): (Option<rust_decimal::Decimal>, String) = sqlx::query_as(
        r#"SELECT mark, code FROM isahl."zc_id_scal-oper_effect-readiness" WHERE id = $1"#,
    )
    .bind(ready_effect_id)
    .fetch_one(&pool)
    .await
    .expect("readiness 叶");
    assert!(
        ready_code.starts_with("C4D-EVR-"),
        "scenario effect leaf MUST use C4D- isolation prefix: {ready_code}"
    );
    assert_eq!(
        ready.map(|v| v.normalize().to_string()).as_deref(),
        Some("0.75")
    );

    // damage 事件 + 目标桥（left=damage, right=mission.targetId）。
    let (damage_code, timeline): (String, serde_json::Value) =
        sqlx::query_as(r#"SELECT code, timeline FROM isahl."zc_id_even-tar_damage" WHERE id = $1"#)
            .bind(dmg_event_id)
            .fetch_one(&pool)
            .await
            .expect("damage 事件");
    assert!(damage_code.starts_with("C4D-DMG-"), "{damage_code}");
    assert_eq!(timeline["c4d"]["targetId"], target.id.to_string());
    let damage_subject: Option<i64> =
        sqlx::query_scalar(r#"SELECT fk_subject FROM isahl."zc_id_even-tar_damage" WHERE id = $1"#)
            .bind(dmg_event_id)
            .fetch_one(&pool)
            .await
            .expect("damage subject");
    assert_eq!(
        damage_subject,
        Some(USER),
        "subject 优先级：mission.operator 先于 observation.operator"
    );
    let matter: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_event_rr_matter" WHERE ref_left = $1 AND ref_right = $2"#,
    )
    .bind(dmg_event_id)
    .bind(target.id)
    .fetch_one(&pool)
    .await
    .expect("毁伤目标桥");
    assert_eq!(matter, 1);

    // 评估操作 → 任务 / 交换 桥。
    let dep: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_operation_rr_dependency" WHERE ref_left = $1 AND ref_right = $2"#,
    )
    .bind(eff_id)
    .bind(mission.id)
    .fetch_one(&pool)
    .await
    .expect("dependency 桥");
    assert_eq!(dep, 1);
    let evt: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_operation_rr_event" WHERE ref_left = $1 AND ref_right = $2"#,
    )
    .bind(eff_id)
    .bind(exchange.id)
    .fetch_one(&pool)
    .await
    .expect("event 桥");
    assert_eq!(evt, 1);

    // 列表读回：effectEvaluationId + effects 摘要。
    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/assessments?exchangeId={}",
            exchange.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let items = body["data"].as_array().expect("列表数组");
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["effectEvaluationId"], eff_id.to_string());
    let listed = items[0]["effects"].as_array().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["resolved"], true, "typed 叶存在 ⇒ resolved=true");
    assert_eq!(listed[0]["value"], "2");
    assert_eq!(listed[0]["unitId"], pcs.to_string());
    assert_eq!(listed[1]["resolved"], true);
    assert_eq!(listed[1]["value"], "0.75");

    // 读径以 typed 叶为权威：直接改叶值后列表读回新值。
    sqlx::query(r#"UPDATE isahl."zc_id_scal-oper_effect-damage" SET mark = 3 WHERE id = $1"#)
        .bind(dmg_effect_id)
        .execute(&pool)
        .await
        .expect("更新 damage 叶");
    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/assessments?exchangeId={}",
            exchange.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let updated = body["data"][0]["effects"]
        .as_array()
        .expect("updated effects");
    assert_eq!(updated[0]["value"], "3", "列表必须从 typed 叶读回权威值");

    // 叶缺失 ⇒ 显式 resolved=false，不静默返回创建期旧值。
    sqlx::query(r#"DELETE FROM isahl."zc_id_scal-oper_effect-readiness" WHERE id = $1"#)
        .bind(ready_effect_id)
        .execute(&pool)
        .await
        .expect("删除 readiness 叶");
    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/assessments?exchangeId={}",
            exchange.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let missing = body["data"][0]["effects"]
        .as_array()
        .expect("missing effects");
    assert_eq!(missing[1]["resolved"], false, "叶缺失必须显式标记");

    // 未知效果类型 ⇒ 400，且不落库。
    let (st, _) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/assessments",
        Some(json!({
            "observationId": observation.id.to_string(),
            "conclusion": "correct",
            "effects": [{"effect": "unknown-effect", "value": "1"}]
        })),
    )
    .await;
    assert_eq!(st, 400);

    // 清理本次夹具（效果叶无场景列，按 id 显式删除）。
    for sql in [
        r#"DELETE FROM isahl."zc_id_event_rr_matter" WHERE ref_left = $1"#,
        r#"DELETE FROM isahl."zc_id_even-tar_damage" WHERE id = $1"#,
    ] {
        sqlx::query(sql)
            .bind(dmg_event_id)
            .execute(&pool)
            .await
            .ok();
    }
    sqlx::query(r#"DELETE FROM isahl."zc_id_scal-oper_effect-damage" WHERE id = $1"#)
        .bind(dmg_effect_id)
        .execute(&pool)
        .await
        .ok();
    sqlx::query(r#"DELETE FROM isahl."zc_id_scal-oper_effect-readiness" WHERE id = $1"#)
        .bind(ready_effect_id)
        .execute(&pool)
        .await
        .ok();
    for sql in [
        r#"DELETE FROM isahl."zc_id_operation_rr_dependency" WHERE ref_left = $1"#,
        r#"DELETE FROM isahl."zc_id_operation_rr_event" WHERE ref_left = $1"#,
    ] {
        sqlx::query(sql).bind(eff_id).execute(&pool).await.ok();
    }
    sqlx::query(r#"DELETE FROM isahl."zc_id_oper-effect_evaluate" WHERE id = $1"#)
        .bind(eff_id)
        .execute(&pool)
        .await
        .ok();
    purge(&pool).await;
}

/// 载体关系（sensor/zone/standard/approval）+ 效果代价 + 战损率只读。
#[tokio::test]
async fn carrier_relations_validation_and_effect_cost() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;

    fn carrier_sql(table: &'static str) -> &'static str {
        match table {
            "zc_id_devi-sensor" => {
                r#"INSERT INTO isahl."zc_id_devi-sensor"
                       (code, notice, dk_scene, dk_factor, dk_function)
                   VALUES ($1, $1,
                           (SELECT id FROM isahl.zc_id_scene WHERE code = 'CA' AND deleted_at IS NULL),
                           (SELECT id FROM isahl.zc_id_factor WHERE code = 'FBD' AND deleted_at IS NULL),
                           (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EX' AND deleted_at IS NULL))
                   RETURNING id"#
            }
            "zc_id_geog-polygon" => {
                r#"INSERT INTO isahl."zc_id_geog-polygon" (code, notice) VALUES ($1, $1) RETURNING id"#
            }
            "zc_id_subj-position" => {
                r#"INSERT INTO isahl."zc_id_subj-position"
                       (code, notice, dk_scene, dk_factor, dk_function)
                   VALUES ($1, $1,
                           (SELECT id FROM isahl.zc_id_scene WHERE code = 'CA' AND deleted_at IS NULL),
                           (SELECT id FROM isahl.zc_id_factor WHERE code = 'FBD' AND deleted_at IS NULL),
                           (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EX' AND deleted_at IS NULL))
                   RETURNING id"#
            }
            "zc_id_stan-prod_quality" => {
                r#"INSERT INTO isahl."zc_id_stan-prod_quality"
                       (code, notice, dk_scene, dk_factor, dk_function)
                   VALUES ($1, $1,
                           (SELECT id FROM isahl.zc_id_scene WHERE code = 'CA' AND deleted_at IS NULL),
                           (SELECT id FROM isahl.zc_id_factor WHERE code = 'FBD' AND deleted_at IS NULL),
                           (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EX' AND deleted_at IS NULL))
                   RETURNING id"#
            }
            _ => panic!("未注册载体表 {table}"),
        }
    }
    let carrier = |code: &'static str, table: &'static str| {
        let pool = pool.clone();
        async move {
            let id: i64 = sqlx::query_scalar(carrier_sql(table))
                .bind(code)
                .fetch_one(&pool)
                .await
                .expect("载体夹具");
            id
        }
    };
    // 非 C4D 载体（canonical 分区）必须被引用校验拒绝。
    let canonical_sensor = carrier("SIM-SEN-01", "zc_id_devi-sensor").await;
    let sensor1 = carrier("C4D-SEN-TEST-1", "zc_id_devi-sensor").await;
    let zone1 = carrier("C4D-ZON-TEST-1", "zc_id_geog-polygon").await;
    let zone2 = carrier("C4D-ZON-TEST-2", "zc_id_geog-polygon").await;
    let post1 = carrier("C4D-POST-TEST-1", "zc_id_subj-position").await;
    let post2 = carrier("C4D-POST-TEST-2", "zc_id_subj-position").await;
    let std1 = carrier("C4D-STD-TEST-1", "zc_id_stan-prod_quality").await;
    // 幂等夹具：上次中断的残留行先清掉（code 无唯一约束）。
    sqlx::query(r#"DELETE FROM isahl."zc_id_rate-attrition" WHERE code = 'C4D-ATR-TEST-1'"#)
        .execute(&pool)
        .await
        .ok();
    let rate_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_rate-attrition" (code, notice, multiply, precision_, uncertainty, start_at)
           VALUES ('C4D-ATR-TEST-1','测试战损率',0.1,2,0.01,now()) RETURNING id"#,
    )
    .fetch_one(&pool)
    .await
    .expect("战损率夹具");

    let scn = create_scenario(&pool, "C4D-SCN-TEST-CAR", None).await;

    // ── Sensor：合法引用 + 派生 code ──────────────────────────────────────
    let recon = ReconTaskRepository::from(pool.clone())
        .create(
            CreateReconTaskRequest {
                code: Some("C4D-RCN-TEST-CAR".into()),
                name: Some("侦察任务".into()),
                scenario_id: Some(scn.id.to_string()),
                sensor_id: Some(sensor1.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("合法 sensor 引用");
    assert_eq!(recon.sensor_code.as_deref(), Some("C4D-SEN-TEST-1"));

    // 侦察区域引用必须落在 C4D-ZON% 载体；非法 id ⇒ 400。
    let recon_zone = ReconTaskRepository::from(pool.clone())
        .create(
            CreateReconTaskRequest {
                code: Some("C4D-RCN-TEST-CAR-Z".into()),
                name: Some("侦察区域".into()),
                scenario_id: Some(scn.id.to_string()),
                region_id: Some(zone1.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("合法 region 引用");
    assert_eq!(
        recon_zone.region_id.as_deref(),
        Some(zone1.to_string().as_str())
    );
    let bad_region = ReconTaskRepository::from(pool.clone())
        .create(
            CreateReconTaskRequest {
                code: Some("C4D-RCN-TEST-CAR-BADZ".into()),
                name: Some("非法区域".into()),
                scenario_id: Some(scn.id.to_string()),
                region_id: Some("999".into()),
                ..Default::default()
            },
            USER,
        )
        .await;
    assert!(
        matches!(bad_region, Err(common::AliothError::BadRequest(_))),
        "未知 region 必须 400"
    );

    let bad = ReconTaskRepository::from(pool.clone())
        .create(
            CreateReconTaskRequest {
                code: Some("C4D-RCN-TEST-BAD".into()),
                name: Some("非法 sensor".into()),
                scenario_id: Some(scn.id.to_string()),
                sensor_id: Some(canonical_sensor.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await;
    assert!(
        matches!(bad, Err(common::AliothError::BadRequest(_))),
        "非 C4D sensor 必须 400"
    );
    let leaked: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_task-commission" WHERE code = 'C4D-RCN-TEST-BAD'"#,
    )
    .fetch_one(&pool)
    .await
    .expect("回滚校验");
    assert_eq!(leaked, 0, "校验失败不得部分提交");

    // ── Target：zone/standard 桥写 + 替换读回 ─────────────────────────────
    let targets = TargetRepository::from(pool.clone());
    let target = targets
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-CAR".into()),
                name: Some("分区目标".into()),
                scenario_id: Some(scn.id.to_string()),
                zone_id: Some(zone1.to_string()),
                standard_id: Some(std1.to_string()),
                loadout: Some(serde_json::json!({
                    "ammunition": [{"type": "5.8mm 步机枪弹", "value": 12, "unit": "box"}],
                    "supplies": [{"type": "单兵口粮", "value": 3, "unit": "box"}],
                })),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("target 载体桥");
    assert_eq!(target.zone_id.as_deref(), Some(zone1.to_string().as_str()));
    assert_eq!(
        target
            .loadout
            .as_ref()
            .and_then(|v| v["ammunition"][0]["value"].as_i64()),
        Some(12),
        "loadout ammunition 必须随 target 回读"
    );
    assert_eq!(
        target.standard_id.as_deref(),
        Some(std1.to_string().as_str())
    );

    let target = targets
        .update(
            target.id,
            UpdateTargetRequest {
                zone_id: Some(zone2.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("target 更新")
        .expect("target 行存在");
    assert_eq!(target.zone_id.as_deref(), Some(zone2.to_string().as_str()));
    assert_eq!(
        target.standard_id.as_deref(),
        Some(std1.to_string().as_str()),
        "未给出的关系保持不变"
    );
    assert_eq!(
        target
            .loadout
            .as_ref()
            .and_then(|v| v["ammunition"][0]["value"].as_i64()),
        Some(12),
        "未给 loadout 的更新保持既有配载"
    );
    // ── IntelRequirement：zone/target 引用必须落在 C4D 载体 ───────────────
    let req_zone = create_intel_requirement(
        &pool,
        &CreateIntelRequirementRequest {
            code: Some("C4D-REQ-TEST-CAR-Z".into()),
            name: Some("需求区域".into()),
            scenario_id: Some(scn.id.to_string()),
            zone_id: Some(zone1.to_string()),
            target_ids: Some(vec![target.id.to_string()]),
            ..Default::default()
        },
        USER,
    )
    .await
    .expect("需求 zone/target 载体");
    assert_eq!(
        req_zone.zone_id.as_deref(),
        Some(zone1.to_string().as_str())
    );
    let bad_req_zone = create_intel_requirement(
        &pool,
        &CreateIntelRequirementRequest {
            code: Some("C4D-REQ-TEST-CAR-BADZ".into()),
            name: Some("非法需求区域".into()),
            scenario_id: Some(scn.id.to_string()),
            zone_id: Some("999".into()),
            ..Default::default()
        },
        USER,
    )
    .await;
    assert!(
        matches!(bad_req_zone, Err(common::AliothError::BadRequest(_))),
        "未知 requirement zone 必须 400"
    );
    let bad_req_target = create_intel_requirement(
        &pool,
        &CreateIntelRequirementRequest {
            code: Some("C4D-REQ-TEST-CAR-BADT".into()),
            name: Some("非法需求目标".into()),
            scenario_id: Some(scn.id.to_string()),
            target_ids: Some(vec!["999".into()]),
            ..Default::default()
        },
        USER,
    )
    .await;
    assert!(
        matches!(bad_req_target, Err(common::AliothError::BadRequest(_))),
        "未知 requirement target 必须 400"
    );

    let (all, active): (i64, i64) = sqlx::query_as(
        r#"SELECT count(*), count(*) FILTER (WHERE deleted_at IS NULL)
             FROM isahl."zc_id_production_r_zone" WHERE code = 'C4D-ZON' AND ref_left = $1"#,
    )
    .bind(target.id)
    .fetch_one(&pool)
    .await
    .expect("zone 桥计数");
    assert_eq!((all, active), (2, 1), "替换 = 软删旧行 + 插入新行");

    // 读径 MUST 钉死 C4D-ZON：同 left 上更新的非本分区桥不得泄漏到 DTO。
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_production_r_zone" (code, ref_left, ref_right) VALUES ('C4D-ZNX', $1, $2)"#,
    )
    .bind(target.id)
    .bind(zone1)
    .execute(&pool)
    .await
    .expect("非本分区桥");
    let reread = TargetRepository::from(pool.clone())
        .get(target.id)
        .await
        .expect("重读 target")
        .expect("target 行存在");
    assert_eq!(
        reread.zone_id.as_deref(),
        Some(zone2.to_string().as_str()),
        "读径必须只看 C4D-ZON 桥"
    );

    // ── Mission：审批岗位桥 ───────────────────────────────────────────────
    let missions = MissionRepository::from(pool.clone());
    let mission = missions
        .create(
            CreateMissionRequest {
                code: Some("C4D-MSN-TEST-CAR".into()),
                notice: Some("授权任务".into()),
                scenario_id: Some(scn.id.to_string()),
                authorization_post_id: Some(post1.to_string()),
                authorization_basis: Some("人读依据".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("mission 审批桥");
    assert_eq!(
        mission.authorization_post_id.as_deref(),
        Some(post1.to_string().as_str())
    );
    let mission = missions
        .update(
            mission.id,
            UpdateMissionRequest {
                authorization_post_id: Some(post2.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("mission 更新")
        .expect("mission 行存在");
    assert_eq!(
        mission.authorization_post_id.as_deref(),
        Some(post2.to_string().as_str())
    );

    // 状态读径以主状态桥为准；JSON status 仅作旧数据回落。
    let confirmed: i64 = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_stus-event" WHERE code = 'scenario-confirmed' AND deleted_at IS NULL LIMIT 1"#,
    )
    .fetch_one(&pool)
    .await
    .expect("confirmed 字典");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status" (code, ref_left, ref_right, created_by_id)
           VALUES ('C4D-PRIMARY-TEST-CAR', $1, $2, 1)"#,
    )
    .bind(mission.id)
    .bind(confirmed)
    .execute(&pool)
    .await
    .expect("mission 状态桥夹具");
    let status_mission = missions
        .get(mission.id)
        .await
        .expect("重读 mission")
        .expect("mission 行存在");
    assert_eq!(
        status_mission.status.as_deref(),
        Some("scenario-confirmed"),
        " status 必须优先读主状态桥"
    );

    // ── IntelProduct：质量标准桥 ──────────────────────────────────────────
    let product = IntelProductRepository::from(pool.clone())
        .create(
            CreateIntelProductRequest {
                code: Some("C4D-INT-TEST-CAR".into()),
                name: Some("情报产品".into()),
                scenario_id: Some(scn.id.to_string()),
                standard_id: Some(std1.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("intel 标准桥");
    assert_eq!(
        product.standard_id.as_deref(),
        Some(std1.to_string().as_str())
    );

    let exchange = ExchangeRepository::from(pool.clone())
        .create(
            CreateExchangeRequest {
                code: Some("C4D-EXC-TEST-CAR".into()),
                name: Some("交换".into()),
                scenario_id: Some(scn.id.to_string()),
                exchange_type: Some("fire".into()),
                action: Some(json!([{"type": "rounds", "value": 1, "unit": "pcs"}])),
                expected: Some(json!([{"type": "rounds", "value": 1, "unit": "pcs"}])),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("exchange");
    // ── Observation：sensor 派生 code ─────────────────────────────────────
    let observation = ObservationRepository::from(pool.clone())
        .create(
            CreateObservationRequest {
                code: Some("C4D-OBS-TEST-CAR".into()),
                name: Some("观测".into()),
                scenario_id: Some(scn.id.to_string()),
                sensor_id: Some(sensor1.to_string()),
                exchange_id: Some(exchange.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("observation sensor 引用");
    assert_eq!(observation.sensor_code.as_deref(), Some("C4D-SEN-TEST-1"));

    // ── Assessment：effectCost 写 cpe 行 + meta/决策 id ───────────────────
    let pcs: i64 = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_unit-container" WHERE code = 'pcs' AND deleted_at IS NULL LIMIT 1"#,
    )
    .fetch_one(&pool)
    .await
    .expect("pcs 单位");
    let h = hub();
    // 非法 unitId：必须在事务前 400，不写 cpe/评估行。
    let (st, body) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/assessments",
        Some(json!({
            "observationId": observation.id.to_string(),
            "conclusion": "closed-loop",
            "scenarioId": scn.id.to_string(),
            "effectCost": {"value": "3.5", "unitId": "9223372036854775000"}
        })),
    )
    .await;
    assert_eq!(st, 400, "{body}");
    let (st, body) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/assessments",
        Some(json!({
            "observationId": observation.id.to_string(),
            "conclusion": "closed-loop",
            "scenarioId": scn.id.to_string(),
            "effectCost": {"value": "3.5", "unitId": pcs.to_string(), "precision": 2, "retainSignal": true}
        })),
    )
    .await;
    assert_eq!(st, 201, "{body}");
    let cost_id: i64 = body["effectCostId"]
        .as_str()
        .expect("effectCostId 响应")
        .parse()
        .unwrap();
    let eff_id: i64 = body["effectEvaluationId"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let (code, mark, unit, precision, retain): (
        String,
        Option<rust_decimal::Decimal>,
        Option<i64>,
        Option<i64>,
        Option<bool>,
    ) = sqlx::query_as(
        r#"SELECT code, mark, sk_unit, precision_, retain_signal FROM isahl."zc_id_scal-cpe" WHERE id = $1"#,
    )
    .bind(cost_id)
    .fetch_one(&pool)
    .await
    .expect("cpe 行");
    assert!(code.starts_with("C4D-CPE-"), "{code}");
    assert_eq!(
        mark.map(|v| v.normalize().to_string()).as_deref(),
        Some("3.5")
    );
    assert_eq!(unit, Some(pcs));
    assert_eq!(precision, Some(2));
    assert_eq!(retain, Some(true));
    let meta: serde_json::Value =
        sqlx::query_scalar(r#"SELECT meta FROM isahl."zc_id_oper-effect_evaluate" WHERE id = $1"#)
            .bind(eff_id)
            .fetch_one(&pool)
            .await
            .expect("effect meta");
    assert_eq!(meta["c4d"]["effectCostId"], cost_id.to_string());
    let decision: serde_json::Value = sqlx::query_scalar(
        r#"SELECT timeline->'c4d' FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-DEC' AND timeline->'c4d'->>'scenarioId' = $1 ORDER BY id DESC LIMIT 1"#,
    )
    .bind(scn.id.to_string())
    .fetch_one(&pool)
    .await
    .expect("决策行");
    assert_eq!(decision["effectCostId"], cost_id.to_string());

    // 省略 effectCost ⇒ 不写 cpe 行。
    let before: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM isahl."zc_id_scal-cpe""#)
        .fetch_one(&pool)
        .await
        .expect("cpe 计数");
    let (st, _) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/assessments",
        Some(json!({
            "observationId": observation.id.to_string(),
            "conclusion": "correct",
            "scenarioId": scn.id.to_string()
        })),
    )
    .await;
    assert_eq!(st, 201);
    let after: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM isahl."zc_id_scal-cpe""#)
        .fetch_one(&pool)
        .await
        .expect("cpe 计数");
    assert_eq!(after, before, "省略 effectCost 不得写 cpe 行");

    // ── 战损率只读列表 ────────────────────────────────────────────────────
    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        "/service/scenario-operations/attrition-rates",
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let items = body["data"].as_array().expect("attrition 数组");
    let rate = items
        .iter()
        .find(|row| row["code"] == "C4D-ATR-TEST-1")
        .expect("C4D-ATR 行");
    assert_eq!(rate["id"], rate_id.to_string());
    assert!(
        rate["multiply"].is_string(),
        "十进制 MUST 以字符串出线：{rate}"
    );
    assert_eq!(rate["multiply"], "0.1");
    assert_eq!(rate["precision"], 2);
    assert!(
        rate["uncertainty"].is_string(),
        "十进制 MUST 以字符串出线：{rate}"
    );
    assert_eq!(rate["uncertainty"], "0.01");

    // ── 清理 ──────────────────────────────────────────────────────────────
    for (sql, id) in [
        (
            r#"DELETE FROM isahl."zc_id_production_r_zone" WHERE ref_left = $1"#,
            target.id,
        ),
        (
            r#"DELETE FROM isahl."zc_id_production_rr_standard" WHERE ref_left = $1"#,
            target.id,
        ),
        (
            r#"DELETE FROM isahl."zc_id_production_rr_standard" WHERE ref_left = $1"#,
            product.id,
        ),
        (
            r#"DELETE FROM isahl."zc_id_operation_rr_approve" WHERE ref_left = $1"#,
            mission.id,
        ),
    ] {
        sqlx::query(sql).bind(id).execute(&pool).await.ok();
    }
    sqlx::query(r#"DELETE FROM isahl."zc_id_scal-cpe" WHERE id = $1"#)
        .bind(cost_id)
        .execute(&pool)
        .await
        .ok();
    sqlx::query(r#"DELETE FROM isahl."zc_id_oper-effect_evaluate" WHERE code LIKE 'C4D-EFF%' AND meta->'c4d'->>'scenarioId' = $1"#)
        .bind(scn.id.to_string())
        .execute(&pool)
        .await
        .ok();
    sqlx::query(r#"DELETE FROM isahl."zc_id_rate-attrition" WHERE code = 'C4D-ATR-TEST-1'"#)
        .execute(&pool)
        .await
        .ok();
    for sql in [
        r#"DELETE FROM isahl."zc_id_devi-sensor" WHERE code LIKE 'C4D-%TEST%' OR code = 'SIM-SEN-01'"#,
        r#"DELETE FROM isahl."zc_id_geog-polygon" WHERE code LIKE 'C4D-%TEST%'"#,
        r#"DELETE FROM isahl."zc_id_subj-position" WHERE code LIKE 'C4D-%TEST%'"#,
        r#"DELETE FROM isahl."zc_id_standard" WHERE code LIKE 'C4D-%TEST%'"#,
    ] {
        sqlx::query(sql).execute(&pool).await.ok();
    }
    purge(&pool).await;
}

// ═══════════ 闸门、回流与留痕（fix-command-center-eval-gaps） ═══════════

/// fresh ns 环境：六态字典行不随 ns 仓发布时由测试自给（已存在则不写）。
/// 审批岗位载体（种子 `C4D-POST-01`）。
async fn authorization_post(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_subj-position" WHERE code = 'C4D-POST-01' AND deleted_at IS NULL LIMIT 1"#,
    )
    .fetch_one(pool)
    .await
    .expect("审批岗位载体 C4D-POST-01")
}

/// 一条可下达任务所需的全部依据：目标、带来源的情报产品、行动交换、审批岗位。
struct IssueKit {
    target: Target,
    exchange: ExchangeRecord,
    product: IntelProduct,
    post: i64,
}

async fn seed_issue_kit(pool: &PgPool, scn: &Scenario, tag: &str) -> IssueKit {
    let event = ScenarioEventRepository::from(pool.clone())
        .create(
            CreateScenarioEventRequest {
                code: Some(format!("C4D-EVT-TEST-{tag}")),
                name: Some("来源".into()),
                scenario_id: Some(scn.id.to_string()),
                event_type: Some("track".into()),
                occurred_at: Some(chrono::Utc::now().to_rfc3339()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("event");
    let product = IntelProductRepository::from(pool.clone())
        .create(
            CreateIntelProductRequest {
                code: Some(format!("C4D-INT-TEST-{tag}")),
                name: Some("产品".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("product");
    add_intel_source(pool, product.id, event.id, USER)
        .await
        .expect("bridge");
    let target = TargetRepository::from(pool.clone())
        .create(
            CreateTargetRequest {
                code: Some(format!("C4D-TGT-TEST-{tag}")),
                name: Some("目标".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("target");
    let exchange = ExchangeRepository::from(pool.clone())
        .create(
            CreateExchangeRequest {
                code: Some(format!("C4D-EXC-TEST-{tag}")),
                name: Some("交换".into()),
                scenario_id: Some(scn.id.to_string()),
                exchange_type: Some("fire".into()),
                action: Some(json!([{"type": "bda", "value": 1, "unit": "pcs"}])),
                expected: Some(json!([{"type": "bda", "value": 1, "unit": "pcs"}])),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("exchange");
    IssueKit {
        target,
        exchange,
        product,
        post: authorization_post(pool).await,
    }
}

/// 草稿任务（`with_post = false` 用于闸门负例）。
async fn draft_mission(
    pool: &PgPool,
    scn: &Scenario,
    kit: &IssueKit,
    tag: &str,
    with_post: bool,
) -> Mission {
    MissionRepository::from(pool.clone())
        .create(
            CreateMissionRequest {
                code: Some(format!("C4D-MSN-TEST-{tag}")),
                notice: Some("任务".into()),
                scenario_id: Some(scn.id.to_string()),
                target_id: Some(kit.target.id.to_string()),
                intel_product_id: Some(kit.product.id.to_string()),
                exchange_id: Some(kit.exchange.id.to_string()),
                authorization_basis: Some("SIM-AUTH".into()),
                authorization_post_id: with_post.then(|| kit.post.to_string()),
                expected_observation: Some(json!({"type": "bda", "value": 1, "unit": "pcs"})),
                action_side: Some(json!({"type": "bda", "value": 1, "unit": "pcs"})),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("mission")
}

async fn plain_observation(pool: &PgPool, scn: &Scenario, tag: &str) -> Observation {
    ObservationRepository::from(pool.clone())
        .create(
            CreateObservationRequest {
                code: Some(format!("C4D-OBS-TEST-{tag}")),
                name: Some("观测".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("observation")
}

#[tokio::test]
async fn assessment_exchange_is_derived_and_validated() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-AEX", None).await;
    let h = hub();
    let loose = plain_observation(&pool, &scn, "AEX-LOOSE").await;
    let (st, body) = http(
        &pool,
        &h,
        actix_web::http::Method::POST,
        "/service/scenario-operations/assessments",
        Some(json!({"observationId": loose.id.to_string(), "conclusion": "replan"})),
    )
    .await;
    assert_eq!(st, 400, "{body}");
    assert!(
        body["message"].as_str().unwrap().contains("定位交换"),
        "{body}"
    );

    let exchange = ExchangeRepository::from(pool.clone())
        .create(
            CreateExchangeRequest {
                code: Some("C4D-EXC-TEST-AEX".into()),
                name: Some("交换".into()),
                scenario_id: Some(scn.id.to_string()),
                exchange_type: Some("fire".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("exchange");
    let linked = ObservationRepository::from(pool.clone())
        .create(
            CreateObservationRequest {
                code: Some("C4D-OBS-TEST-AEX-LINKED".into()),
                name: Some("观测".into()),
                scenario_id: Some(scn.id.to_string()),
                exchange_id: Some(exchange.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("observation");
    let (st, body) = http(
        &pool,
        &h,
        actix_web::http::Method::POST,
        "/service/scenario-operations/assessments",
        Some(json!({"observationId": linked.id.to_string(), "conclusion": "replan"})),
    )
    .await;
    assert_eq!(st, 201, "{body}");
    assert_eq!(body["exchangeId"], json!(exchange.id.to_string()));
    let (st, body) = http(
        &pool,
        &h,
        actix_web::http::Method::POST,
        "/service/scenario-operations/assessments",
        Some(json!({"observationId": linked.id.to_string(), "conclusion": "replan", "exchangeId": "1"})),
    )
    .await;
    assert_eq!(st, 404, "{body}");
    purge(&pool).await;
}

#[tokio::test]
async fn observations_filter_by_target_and_validate_target() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-OBT", None).await;
    let h = hub();
    let targets = TargetRepository::from(pool.clone());
    let make = |tag: &'static str| {
        let targets = targets.clone();
        let scn = scn.id.to_string();
        async move {
            targets
                .create(
                    CreateTargetRequest {
                        code: Some(format!("C4D-TGT-TEST-OBT-{tag}")),
                        name: Some("目标".into()),
                        scenario_id: Some(scn),
                        ..Default::default()
                    },
                    USER,
                )
                .await
                .expect("target")
        }
    };
    let target_a = make("A").await;
    let target_b = make("B").await;
    let observations = ObservationRepository::from(pool.clone());
    let observe = |tag: &'static str, target: Option<String>| {
        let observations = observations.clone();
        let scn = scn.id.to_string();
        async move {
            observations
                .create(
                    CreateObservationRequest {
                        code: Some(format!("C4D-OBS-TEST-OBT-{tag}")),
                        name: Some("观测".into()),
                        scenario_id: Some(scn),
                        target_id: target,
                        ..Default::default()
                    },
                    USER,
                )
                .await
                .expect("observation")
        }
    };
    let observation_a = observe("A", Some(target_a.id.to_string())).await;
    let bridge_target: Option<i64> = sqlx::query_scalar(
        r#"SELECT ref_right FROM isahl."zc_id_oper-observe_prj_rr_target"
            WHERE ref_left = $1 AND deleted_at IS NULL"#,
    )
    .bind(observation_a.id)
    .fetch_optional(&pool)
    .await
    .expect("bridge row");
    assert_eq!(
        bridge_target,
        Some(target_a.id),
        "观测↔目标桥必须与观测同事务落行"
    );
    observe("B", Some(target_b.id.to_string())).await;
    observe("NONE", None).await;
    let (st, body) = http(
        &pool,
        &h,
        actix_web::http::Method::GET,
        &format!(
            "/service/scenario-operations/observations?scenarioId={}&targetId={}",
            scn.id, target_a.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["data"]["total"], 1, "{body}");
    assert_eq!(body["data"]["items"][0]["id"], observation_a.id.to_string());
    assert_eq!(
        observation_a.target_id.as_deref(),
        Some(target_a.id.to_string().as_str())
    );
    let invalid = observations
        .create(
            CreateObservationRequest {
                code: Some("C4D-OBS-TEST-OBT-INVALID".into()),
                name: Some("观测".into()),
                scenario_id: Some(scn.id.to_string()),
                target_id: Some("1".into()),
                ..Default::default()
            },
            USER,
        )
        .await;
    assert!(invalid.is_err(), "targetId 不在 C4D-TGT% 分区 ⇒ 不落库");
    purge(&pool).await;
}

#[tokio::test]
async fn observation_update_merges_meta_and_requires_same_scenario() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn_a = create_scenario(&pool, "C4D-SCN-TEST-OBS-A", None).await;
    let scn_b = create_scenario(&pool, "C4D-SCN-TEST-OBS-B", None).await;
    let target_a = TargetRepository::from(pool.clone())
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-OBS-A".into()),
                name: Some("目标A".into()),
                scenario_id: Some(scn_a.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("target A");
    let mission_b = MissionRepository::from(pool.clone())
        .create(
            CreateMissionRequest {
                code: Some("C4D-MSN-TEST-OBS-B".into()),
                notice: Some("任务B".into()),
                scenario_id: Some(scn_b.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("mission B");
    let repo = ObservationRepository::from(pool.clone());
    let original = repo
        .create(
            CreateObservationRequest {
                code: Some("C4D-OBS-TEST-OBS-MERGE".into()),
                name: Some("合并前".into()),
                comments: Some("保留备注".into()),
                scenario_id: Some(scn_a.id.to_string()),
                target_id: Some(target_a.id.to_string()),
                observed: Some(json!([{"type": "bda", "value": 1, "unit": "pcs"}])),
                attachments: Some(vec![3_555_717_000_000_009]),
                voice: Some(json!({
                    "format": "wav",
                    "durationSec": 1.2,
                    "bytes": 100,
                    "fileId": "3555717000000010"
                })),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("observation");
    let updated = repo
        .update(
            original.id,
            UpdateObservationRequest {
                name: Some("合并后".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("update")
        .expect("row");
    assert_eq!(updated.name.as_deref(), Some("合并后"));
    assert_eq!(updated.comments.as_deref(), Some("保留备注"));
    assert_eq!(updated.scenario_id, original.scenario_id);
    assert_eq!(updated.target_id, original.target_id);
    assert_eq!(updated.observed, original.observed);
    assert_eq!(updated.attachments, original.attachments);
    assert_eq!(updated.voice, original.voice);

    let h = hub();
    // 空 scenarioId 不得落无想定分区。
    let (st, body) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/observations",
        Some(json!({"name": "无想定", "observed": []})),
    )
    .await;
    assert_eq!(st, 400, "{body}");
    // 引用异想定任务不得写入。
    let (st, body) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/observations",
        Some(json!({
            "name": "跨想定",
            "scenarioId": scn_a.id.to_string(),
            "missionId": mission_b.id.to_string(),
            "observed": []
        })),
    )
    .await;
    assert_eq!(st, 400, "{body}");
    // PUT 改想定归属必须拒绝，且原行不被修改。
    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        &format!("/service/scenario-operations/observations/{}", original.id),
        Some(json!({"scenarioId": scn_b.id.to_string()})),
    )
    .await;
    assert_eq!(st, 400, "{body}");
    let reread = repo.get(original.id).await.expect("read").expect("row");
    assert_eq!(reread.scenario_id, original.scenario_id);
    purge(&pool).await;
}

#[tokio::test]
async fn replay_package_covers_chain_and_detects_content_tamper() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    sqlx::query(
        r#"DELETE FROM isahl."zc_id_mili-observation" WHERE code LIKE 'C4D-REQ-TEST-RPK%'"#,
    )
    .execute(&pool)
    .await
    .expect("清理回放需求夹具");
    let scn = create_scenario(&pool, "C4D-SCN-TEST-RPK", None).await;
    let requirement = insert_test_requirement(&pool, "C4D-REQ-TEST-RPK", scn.id).await;
    let kit = seed_issue_kit(&pool, &scn, "RPK").await;
    let mission = draft_mission(&pool, &scn, &kit, "RPK", true).await;
    let h = hub();
    let (st, observation) = http(
        &pool,
        &h,
        actix_web::http::Method::POST,
        "/service/scenario-operations/observations",
        Some(json!({
            "code": "C4D-OBS-TEST-RPK",
            "name": "bda",
            "scenarioId": scn.id.to_string(),
            "exchangeId": kit.exchange.id.to_string(),
            "missionId": mission.id.to_string(),
            "observed": [{"type": "bda", "value": 1, "unit": "pcs"}],
            "observedAt": chrono::Utc::now().to_rfc3339()
        })),
    )
    .await;
    assert_eq!(st, 201, "{observation}");
    let (st, _) = http(
        &pool,
        &h,
        actix_web::http::Method::POST,
        "/service/scenario-operations/assessments",
        Some(json!({"observationId": observation["id"].as_str().unwrap(), "conclusion": "closed-loop"})),
    )
    .await;
    assert_eq!(st, 201);

    let exported = replay::export(&pool, USER, scn.id).await.expect("导出");
    let objects = &exported["package"]["objects"];
    assert!(
        objects["missions"][0]["id"].is_string(),
        "回放包 id MUST 为 JSON string（ID_JSON_PRECISION）"
    );
    assert!(
        objects["intelSources"][0]["ref_left"].is_string(),
        "回放包 ref_left MUST 为 JSON string（ID_JSON_PRECISION）"
    );
    for (key, len) in [
        ("targets", 1),
        ("missions", 1),
        ("exchanges", 1),
        ("observations", 1),
        ("assessments", 1),
        ("intelProducts", 1),
        ("intelRequirements", 1),
        ("intelSources", 1),
        ("reconTasks", 0),
        ("reconReports", 0),
        ("receipts", 0),
        ("loopEvaluations", 2),
        ("damageEvents", 0),
    ] {
        assert_eq!(
            objects[key].as_array().map(Vec::len),
            Some(len),
            "对象集 {key}"
        );
    }
    let hash = exported["contentHash"].as_str().unwrap();
    assert_eq!(hash.len(), 64, "{hash}");
    let timeline = exported["package"]["timeline"].as_array().unwrap();
    assert!(timeline
        .iter()
        .all(|entry| !entry["occurredAt"].as_str().unwrap_or("").is_empty()));
    assert!(timeline
        .iter()
        .any(|entry| entry["kind"] == json!("intel_requirement")
            && entry["id"] == json!(requirement.to_string())));
    let replay_id: i64 = exported["replayId"].as_str().unwrap().parse().unwrap();
    replay::view(&pool, replay_id).await.expect("未篡改可读");

    // 只改内容（结构仍在）：哈希不匹配 ⇒ 409。
    sqlx::query(
        r#"UPDATE isahl."zc_id_even-log"
              SET timeline = jsonb_set(timeline, '{c4d,package,objects,intelRequirements,0,notice}', to_jsonb('篡改'::text))
            WHERE id = $1"#,
    )
    .bind(replay_id)
    .execute(&pool)
    .await
    .expect("注入内容篡改");
    let err = replay::view(&pool, replay_id)
        .await
        .expect_err("内容篡改必须失败");
    assert!(format!("{err}").contains("哈希"), "{err}");
    sqlx::query(
        r#"DELETE FROM isahl."zc_id_mili-observation" WHERE code LIKE 'C4D-REQ-TEST-RPK%'"#,
    )
    .execute(&pool)
    .await
    .expect("清理回放需求夹具");
    purge(&pool).await;
}

#[tokio::test]
async fn stream_filters_scenario_and_signals_truncated_backfill() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn_a = create_scenario(&pool, "C4D-SCN-TEST-STR-A", None).await;
    let scn_b = create_scenario(&pool, "C4D-SCN-TEST-STR-B", None).await;
    let scenario_a = scn_a.id.to_string();
    let scenario_b = scn_b.id.to_string();
    let h = hub();
    for scenario in [&scenario_a, &scenario_b] {
        h.emit(
            &pool,
            "target",
            "created",
            1,
            Some(scenario.as_str()),
            USER,
            None,
            json!({}),
        )
        .await
        .expect("事件");
    }
    let own = events::events_after(&pool, None, 100, Some(scenario_a.as_str()))
        .await
        .expect("按想定补发");
    assert!(!own.is_empty());
    assert!(own
        .iter()
        .all(|record| record.scenario_id.as_deref() == Some(scenario_a.as_str())));

    // 缺口超过上限：先发对账帧再转实时；实时帧按想定过滤。
    let bus = Arc::new(InMemoryEventBus::with_capacity(16));
    use common::event_bus::DomainEventBus;
    let rx = bus.subscribe(events::CHANNEL).await.expect("subscribe");
    let (tx, mut out) = common::progress::progress_channel(16);
    let forward = tokio::spawn(events::forward_records(
        Vec::new(),
        rx,
        tx,
        Some(scenario_a.clone()),
        true,
    ));
    let first = out.recv().await.expect("对账帧");
    assert_eq!(first.label, "backfill-truncated");
    assert_eq!(
        first.data.as_ref().and_then(|data| data.get("reconcile")),
        Some(&json!(true))
    );
    for (scenario, entity) in [(scenario_b, 2_i64), (scenario_a, 3_i64)] {
        let event = common::event_bus::DomainEvent::new(
            "probe",
            "test",
            entity,
            json!({"eventId": entity.to_string(), "entityId": entity.to_string(), "scenarioId": scenario}),
        )
        .expect("event");
        bus.publish(events::CHANNEL, &event).await.expect("publish");
    }
    let delivered = out.recv().await.expect("本想定的实时帧");
    assert_eq!(
        delivered
            .data
            .as_ref()
            .and_then(|data| data.get("entityId")),
        Some(&json!("3")),
        "其他想定的帧被过滤"
    );
    forward.abort();
    purge(&pool).await;
}

/// 图像回传：附件文件 id 与传感器快照原样写入并读回（`meta.c4d.*`）。
#[tokio::test]
async fn observation_attachments_and_track_roundtrip() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-IMG", None).await;
    let repo = ObservationRepository::from(pool.clone());
    let file_id: i64 = 3_555_717_000_000_001;
    let created = repo
        .create(
            CreateObservationRequest {
                code: Some("C4D-OBS-TEST-IMG".into()),
                name: Some("图像回传".into()),
                scenario_id: Some(scn.id.to_string()),
                observed: Some(json!([{"type": "image", "value": 1, "unit": "pcs"}])),
                track: Some(json!([{
                    "lat": 31.2304,
                    "lon": 121.4737,
                    "accuracy": 8.5,
                    "altitude": 12.0,
                    "bearing": 93.2,
                    "at": "2026-12-01T09:00:00Z"
                }])),
                quality: Some(
                    json!({"source": "device", "camera": "rear", "width": 1280, "height": 960}),
                ),
                attachments: Some(vec![file_id]),
                voice: Some(json!({
                    "format": "m4a",
                    "mime": "audio/mp4",
                    "durationSec": 3.4,
                    "bytes": 1234,
                    "base64": "AAAAGGZ0eXBpc29t",
                    "capturedAt": "2026-12-01T09:00:05Z"
                })),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("observation");
    let read = repo.get(created.id).await.expect("read").expect("row");
    // 附件 id 为 zuid 量级（ID_JSON_PRECISION）：meta 落库/wire 均为 string。
    assert_eq!(read.attachments, Some(json!([file_id.to_string()])));
    let track = read.track.expect("track");
    assert_eq!(track.as_array().map(|a| a.len()), Some(1));
    assert_eq!(track[0]["bearing"], json!(93.2));
    let voice = read.voice.expect("voice");
    assert_eq!(voice["durationSec"], json!(3.4));
    assert_eq!(voice["format"], json!("m4a"));
    // 列表/读径投影剔除 base64，只留元数据。
    assert!(voice.get("base64").is_none());

    // 完整语音载荷（含 base64）走专用端点。
    let h = hub();
    let (st, full) = http(
        &pool,
        &h,
        actix_web::http::Method::GET,
        &format!(
            "/service/scenario-operations/observations/{}/voice",
            created.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{full}");
    assert_eq!(full["format"], json!("m4a"));
    assert!(full["base64"].as_str().is_some_and(|s| !s.is_empty()));

    // 转写合并（authz-free 仓储层）：文本入 voice.transcript，返回值剔除 base64。
    let merged = alioth_service_scenario_operations::repositories::save_voice_transcript(
        &pool,
        created.id,
        "前方三百米发现装甲车两辆",
    )
    .await
    .expect("merge")
    .expect("voice");
    assert_eq!(merged["transcript"], json!("前方三百米发现装甲车两辆"));
    assert!(merged.get("base64").is_none());
    let reread = repo.get(created.id).await.expect("read").expect("row");
    assert_eq!(
        reread.voice.expect("voice")["transcript"],
        json!("前方三百米发现装甲车两辆")
    );

    // HTTP 写径：与 crud_update 同口径（NGAC update + RLS）。测试库未给 USER 授 observations 的
    // update 权时 403 是正确行为；若已授权则必须落库。
    let (st, voice_after) = http(
        &pool,
        &h,
        actix_web::http::Method::PUT,
        &format!(
            "/service/scenario-operations/observations/{}/voice/transcript",
            created.id
        ),
        Some(json!({"text": "第二次转写"})),
    )
    .await;
    match st {
        200 => {
            assert_eq!(voice_after["transcript"], json!("第二次转写"));
            assert!(voice_after.get("base64").is_none());
        }
        403 => {
            let message = voice_after.to_string();
            assert!(message.contains("lacks 'update'"), "{message}");
        }
        other => panic!("unexpected status {other}: {voice_after}"),
    }

    // 行级可见性：X-Visible-Ids 不含该行 ⇒ 读/写都按不存在处理（与 crud_get/crud_update 同口径）。
    let (st, _) = http_visible(
        &pool,
        &h,
        actix_web::http::Method::GET,
        &format!(
            "/service/scenario-operations/observations/{}/voice",
            created.id
        ),
        None,
        "1",
    )
    .await;
    assert_eq!(st, 404);
    let (st, denied) = http_visible(
        &pool,
        &h,
        actix_web::http::Method::PUT,
        &format!(
            "/service/scenario-operations/observations/{}/voice/transcript",
            created.id
        ),
        Some(json!({"text": "越权写入"})),
        "1",
    )
    .await;
    // 与 crud_update 同序：NGAC 先行（未授权 ⇒ 403），已授权库上才轮到 RLS（⇒ 404）。永不放行。
    assert!(st != 200, "{denied}");
    match st {
        403 => assert!(denied.to_string().contains("lacks 'update'"), "{denied}"),
        404 => {}
        other => panic!("unexpected status {other}: {denied}"),
    }
    let (st, ok_voice) = http_visible(
        &pool,
        &h,
        actix_web::http::Method::GET,
        &format!(
            "/service/scenario-operations/observations/{}/voice",
            created.id
        ),
        None,
        &created.id.to_string(),
    )
    .await;
    assert_eq!(st, 200, "{ok_voice}");
    assert!(ok_voice["base64"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(read.quality.expect("quality")["camera"], json!("rear"));
}

/// 语音载荷的两种互斥形态（add-voice-file-attachment）：文件引用 `fileId` / 内嵌 `base64`。
/// 形态校验在 HTTP 写径（`POST /observations` 与通用 `PUT /observations/{id}`）。
#[tokio::test]
async fn observation_voice_file_reference_and_inline_forms() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-VOICE", None).await;
    let h = hub();
    let code = "C4D-OBS-TEST-VOICE";
    let base = json!({
        "code": code,
        "name": "语音回报",
        "scenarioId": scn.id.to_string(),
        "observed": [{"type": "voice", "value": 5, "unit": "s"}]
    });
    // 平台文件 id 为 zuid 量级：wire 与存储一律 string。
    let file_id = "3588000000000000123";
    let voice_ref = json!({
        "format": "wav",
        "mime": "audio/wav",
        "durationSec": 5.0,
        "bytes": 160_044,
        "capturedAt": "2026-12-20T05:00:00Z",
        "fileId": file_id
    });
    let voice_inline = json!({
        "format": "wav",
        "mime": "audio/wav",
        "durationSec": 3.4,
        "bytes": 1234,
        "capturedAt": "2026-12-20T05:00:05Z",
        "base64": "AAAAGGZ0eXBpc29t"
    });
    let with_voice = |voice: serde_json::Value| {
        let mut body = base.clone();
        body["voice"] = voice;
        body
    };
    let observations = "/service/scenario-operations/observations";
    let live_rows = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM isahl.\"zc_id_oper-observe_prj\" WHERE code = $1 AND deleted_at IS NULL",
        )
        .bind(code)
        .fetch_one(&pool)
        .await
        .expect("count")
    };

    // 文件引用：创建 201；读投影与 GET …/voice 带 fileId 且无 base64；转写合并不丢 fileId。
    let (st, created) = http(
        &pool,
        &h,
        Method::POST,
        observations,
        Some(with_voice(voice_ref.clone())),
    )
    .await;
    assert_eq!(st, 201, "{created}");
    let id = created["id"]
        .as_str()
        .expect("观测 id 为 string")
        .to_string();
    assert_eq!(created["voice"]["fileId"], json!(file_id));
    assert!(created["voice"].get("base64").is_none());
    let voice_path = format!("{observations}/{id}/voice");
    let (st, meta) = http(&pool, &h, Method::GET, &voice_path, None).await;
    assert_eq!(st, 200, "{meta}");
    assert_eq!(meta["fileId"], json!(file_id));
    assert!(meta.get("base64").is_none());
    let merged = alioth_service_scenario_operations::repositories::save_voice_transcript(
        &pool,
        created["id"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .expect("观测 id 可解析"),
        "前方三百米发现装甲车两辆",
    )
    .await
    .expect("merge")
    .expect("voice");
    assert_eq!(merged["transcript"], json!("前方三百米发现装甲车两辆"));
    assert_eq!(merged["fileId"], json!(file_id));
    assert!(merged.get("base64").is_none());
    assert_eq!(live_rows(pool.clone()).await, 1);

    // 形态非法：既无 fileId 也无 base64 / 两者并存 / fileId 为 number / 空串 / null / 非对象 ⇒ 400，且不落库。
    let malformed = vec![
        (json!({}), "既无 fileId 也无 base64"),
        (
            {
                let mut v = voice_ref.clone();
                v["base64"] = json!("AAAAGGZ0eXBpc29t");
                v
            },
            "两者并存",
        ),
        (
            {
                let mut v = voice_ref.clone();
                v["fileId"] = json!(3_588_000_000_000_000_i64);
                v
            },
            "fileId 为 number",
        ),
        (
            {
                let mut v = voice_ref.clone();
                v["fileId"] = json!("  ");
                v
            },
            "fileId 为空白串",
        ),
        (
            {
                let mut v = voice_ref.clone();
                v["fileId"] = serde_json::Value::Null;
                v
            },
            "fileId 为 null",
        ),
        (json!("voice/1/pcs"), "非对象"),
    ];
    for (voice, label) in &malformed {
        let (st, body) = http(
            &pool,
            &h,
            Method::POST,
            observations,
            Some(with_voice(voice.clone())),
        )
        .await;
        assert_eq!(st, 400, "{label}: {body}");
    }
    assert_eq!(live_rows(pool.clone()).await, 1, "非法形态不得落库");

    // 通用更新同样校验：非法形态在 NGAC 之前即 400。
    for (voice, label) in &malformed {
        let (st, body) = http(
            &pool,
            &h,
            Method::PUT,
            &format!("{observations}/{id}"),
            Some(json!({ "voice": voice.clone() })),
        )
        .await;
        assert_eq!(st, 400, "PUT {label}: {body}");
    }
    // 内嵌超过 2 MiB：请求体先被 `Json` 提取器的载荷上限拦下（413），到不了处理函数；
    // 2 MiB 的写径不变量由 `handlers::extra::voice_form_tests` 直接覆盖。
    let oversized = {
        let mut v = voice_inline.clone();
        v["base64"] = json!("A".repeat(2 * 1024 * 1024));
        v
    };
    let st = http_status(
        &pool,
        &h,
        Method::POST,
        observations,
        Some(with_voice(oversized.clone())),
    )
    .await;
    assert_eq!(st, 413);
    let st = http_status(
        &pool,
        &h,
        Method::PUT,
        &format!("{observations}/{id}"),
        Some(json!({ "voice": oversized })),
    )
    .await;
    assert_eq!(st, 413);
    assert_eq!(live_rows(pool.clone()).await, 1, "超限不得落库");
    // `voice: null`（不带语音）不被形态校验拦截：其后是否落库由通用更新与 NGAC 决定
    // （测试库未给 USER 授 observations 的 update 权时 403 是正确行为），这里只断言不是 400。
    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        &format!("{observations}/{id}"),
        Some(json!({ "voice": serde_json::Value::Null })),
    )
    .await;
    assert!(matches!(st, 200 | 403), "unexpected status {st}: {body}");

    // 内嵌形态仍被接受：创建 201，GET …/voice 返回 base64 本体。
    let (st, created_inline) = http(
        &pool,
        &h,
        Method::POST,
        observations,
        Some(with_voice(voice_inline.clone())),
    )
    .await;
    assert_eq!(st, 201, "{created_inline}");
    let id_inline = created_inline["id"].as_str().expect("观测 id 为 string");
    assert!(created_inline["voice"].get("base64").is_none());
    let (st, full) = http(
        &pool,
        &h,
        Method::GET,
        &format!("{observations}/{id_inline}/voice"),
        None,
    )
    .await;
    assert_eq!(st, 200, "{full}");
    assert_eq!(full["base64"], json!("AAAAGGZ0eXBpc29t"));

    // 不带语音（缺省 / null）照常创建。
    for body in [base.clone(), with_voice(serde_json::Value::Null)] {
        let (st, created_plain) = http(&pool, &h, Method::POST, observations, Some(body)).await;
        assert_eq!(st, 201, "{created_plain}");
    }
    // 文件引用 1 + 内嵌 1 + 无语音 2；被拒的请求一条都没落库。
    assert_eq!(live_rows(pool.clone()).await, 4);
    purge(&pool).await;
}

/// `DELETE /observations/{id}`：通用软删 + `deleted` 领域事件；读径与列表不再返回；未认证 401。
/// 浏览器 e2e 靠这条路由自收口，不再依赖启动期的整批清理。
#[tokio::test]
async fn observation_delete_soft_removes_and_publishes_event() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-OBS-DEL", None).await;
    let _h = hub();
    let observation = plain_observation(&pool, &scn, "OBS-DEL").await;
    let id = observation.id.to_string();
    let uri = format!("/service/scenario-operations/observations/{id}");

    // 读径断言走仓储（与本文件其他观测用例一致）：通用 HTTP `GET /{id}` 另带 DK 坐标声明校验，不属本用例范围
    let repo = ObservationRepository::from(pool.clone());
    assert!(
        repo.get(observation.id)
            .await
            .expect("删除前读径")
            .is_some(),
        "删除前读径应可见"
    );

    // 未认证：401 且观测不变（不带 RequestContext 的裸 app）
    {
        use actix_web::{test as httptest, web, App};
        let hub = hub();
        let app = httptest::init_service(
            App::new()
                .app_data(web::Data::new(pool.clone()))
                .app_data(web::Data::new(hub))
                .configure(alioth_service_scenario_operations::register_service_routes),
        )
        .await;
        let resp = httptest::call_service(
            &app,
            httptest::TestRequest::default()
                .method(Method::DELETE)
                .uri(&uri)
                .to_request(),
        )
        .await;
        assert_eq!(resp.status().as_u16(), 401, "未认证删除必须 401");
    }
    assert!(
        repo.get(observation.id).await.expect("读径").is_some(),
        "被拒的删除不得改动观测"
    );

    // 认证删除：成功（204 无响应体，不走 `http()` 夹具的 JSON 解析），发布 deleted 事件
    let deleted = {
        use actix_web::{dev::Service as _, test as httptest, web, App, HttpMessage};
        let ctx = common::context::RequestContext::with_username(USER, "read@test.local", "read");
        let hub = hub();
        let app = httptest::init_service(
            App::new()
                .app_data(web::Data::new(pool.clone()))
                .app_data(web::Data::new(hub))
                .wrap_fn(move |req, srv| {
                    req.extensions_mut().insert(ctx.clone());
                    srv.call(req)
                })
                .configure(alioth_service_scenario_operations::register_service_routes),
        )
        .await;
        let resp = httptest::call_service(
            &app,
            httptest::TestRequest::default()
                .method(Method::DELETE)
                .uri(&uri)
                .to_request(),
        )
        .await;
        resp.status().as_u16()
    };
    assert_eq!(deleted, 204, "软删成功返回 204");
    let records = events::events_after(&pool, None, 200, Some(scn.id.to_string().as_str()))
        .await
        .expect("事件补发");
    let deleted_event = records
        .iter()
        .find(|record| {
            record.action.as_deref() == Some("deleted")
                && record.entity_id.as_deref() == Some(id.as_str())
        })
        .expect("观测的 deleted 领域事件必须落库");
    // 事件名与正本同源（`events::event_name` 唯一构造），不写字面量
    assert_eq!(
        deleted_event.event_type.as_deref(),
        Some(events::event_name("observation", "deleted").as_str())
    );
    assert_eq!(
        deleted_event.actor_id.as_deref(),
        Some(USER.to_string().as_str())
    );

    // 删除后：读径不可见、列表不含；行仍在（软删，非物理删除）
    assert!(
        repo.get(observation.id).await.expect("读径").is_none(),
        "软删后读径应不可见"
    );
    let listed = repo.list(&list_query()).await.expect("列表");
    assert!(
        listed.items.iter().all(|item| item.id != observation.id),
        "软删后列表不得包含该观测"
    );
    let row_exists: (i64,) = sqlx::query_as(
        "SELECT count(*) FROM isahl.\"zc_id_oper-observe_prj\" WHERE id = $1 AND deleted_at IS NOT NULL",
    )
    .bind(observation.id)
    .fetch_one(&pool)
    .await
    .expect("软删行校验");
    assert_eq!(row_exists.0, 1, "软删除必须保留行并标记删除时间");

    purge(&pool).await;
}

/// 观测经服务自有写径创建后登记 NGAC 行级锚点（fix-observation-create-ngac-anchor）。
/// 与平台通用创建径同式：创建者的读写权由判定时刻派生，但列表可见集按锚点的 `resource_type` 枚举——
/// 不登记，席位就在观测列表里看不到自己刚上报的观测。锚点零授权语义：不扇出任何关联。
#[tokio::test]
async fn observation_create_registers_row_level_ngac_anchor() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-OBS-OA", None).await;
    let h = hub();
    let associations = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM isahl_auth.ngac_association")
            .fetch_one(&pool)
            .await
            .expect("关联计数")
    };
    let associations_before = associations().await;

    // 经 HTTP 写径创建（与席位上报同一条路）
    let body = json!({
        "name": "锚点登记",
        "scenarioId": scn.id.to_string(),
        "observed": [{"type": "vehicle", "value": 2, "unit": "vehicle"}],
    });
    let (st, created) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/observations",
        Some(body),
    )
    .await;
    assert_eq!(st, 201, "{created}");
    let id: i64 = created["id"]
        .as_str()
        .expect("string id")
        .parse()
        .expect("id 数值");

    let anchors = sqlx::query_as::<_, (String, i64, Option<String>, Option<i64>, String)>(
        "SELECT o_name, fk_resource, resource_identifier, created_by_id, resource_type \
         FROM isahl_auth.ngac_object_attribute \
         WHERE resource_type = 'observations' AND fk_resource = $1 AND deleted_at IS NULL",
    )
    .bind(id)
    .fetch_all(&pool)
    .await
    .expect("锚点查询");
    assert_eq!(anchors.len(), 1, "创建后恰有一行锚点：{anchors:?}");
    let (o_name, fk_resource, identifier, created_by, resource_type) = &anchors[0];
    assert_eq!(*fk_resource, id, "锚点指向新建观测");
    assert_eq!(
        resource_type, "observations",
        "与 PEP 资源映射、授权矩阵种子同名"
    );
    assert_eq!(
        o_name,
        &format!("observations-{id}"),
        "平台命名：{resource_type}-{id}"
    );
    assert_eq!(*created_by, Some(USER), "锚点记录创建者");
    // 可读标识按 NGAC_SPEC §2.2.1 的优先级 notice → code 取值：有名称时是名称
    assert_eq!(
        identifier.as_deref(),
        Some("锚点登记"),
        "有名称的观测以名称为可读标识"
    );
    // 锚点登记不扇出授权：关联面一行不增
    assert_eq!(
        associations().await,
        associations_before,
        "创建 MUST NOT 新增关联"
    );

    // 无名称的观测：可读标识回落到业务 code
    let (st, unnamed) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/observations",
        Some(json!({
            "scenarioId": scn.id.to_string(),
            "observed": [{"type": "vehicle", "value": 1, "unit": "vehicle"}],
        })),
    )
    .await;
    assert_eq!(st, 201, "{unnamed}");
    let unnamed_id: i64 = unnamed["id"]
        .as_str()
        .expect("string id")
        .parse()
        .expect("id 数值");
    let (unnamed_identifier,): (Option<String>,) = sqlx::query_as(
        "SELECT resource_identifier FROM isahl_auth.ngac_object_attribute \
         WHERE resource_type = 'observations' AND fk_resource = $1 AND deleted_at IS NULL",
    )
    .bind(unnamed_id)
    .fetch_one(&pool)
    .await
    .expect("锚点查询");
    assert_eq!(
        unnamed_identifier.as_deref(),
        unnamed["code"].as_str(),
        "无名称的观测以业务 code 为可读标识"
    );

    // 幂等：同一条观测再登记一次仍是这一行
    crud::register_created_resource_ngac::<Observation>(&pool, id, USER).await;
    let anchor_rows: (i64,) = sqlx::query_as(
        "SELECT count(*) FROM isahl_auth.ngac_object_attribute \
         WHERE resource_type = 'observations' AND fk_resource = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("锚点计数");
    assert_eq!(anchor_rows.0, 1, "重复登记不产生第二行");

    purge(&pool).await;
}

// ═══════════════ 观测想定归属不变量与按想定读面（fix-v-command-scenario-scope-and-contract） ═══════════════

async fn observation_row_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar::<_, i64>(r#"SELECT count(*) FROM isahl."zc_id_oper-observe_prj""#)
        .fetch_one(pool)
        .await
        .expect("观测行计数")
}

/// 写径不变量：不带 `scenarioId` 的观测 MUST 400 且不落库——三屏列表都按想定向服务端取数，
/// 无归属行在任何想定下都不可见（「未关联任务的快捷上报三屏皆不见」的缺陷回归）。
#[tokio::test]
async fn observation_without_scenario_is_rejected_and_not_persisted() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let h = hub();
    let before = observation_row_count(&pool).await;

    let (st, body) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/observations",
        Some(json!({
            "name": "无归属上报",
            "observed": [{"type": "target", "value": 1, "unit": "pcs"}],
        })),
    )
    .await;
    assert_eq!(st, 400, "{body}");
    assert_eq!(observation_row_count(&pool).await, before, "拒绝后不得落库");

    purge(&pool).await;
}

/// `GET /observations?scenarioId=` 列表里命中指定观测的行数。
async fn observation_hits_under_scenario(
    pool: &PgPool,
    h: &EventHub,
    scenario: i64,
    id: &serde_json::Value,
) -> usize {
    let (st, listed) = http(
        pool,
        h,
        actix_web::http::Method::GET,
        &format!("/service/scenario-operations/observations?scenarioId={scenario}"),
        None,
    )
    .await;
    assert_eq!(st, 200, "{listed}");
    listed["data"]["items"]
        .as_array()
        .expect("items 数组")
        .iter()
        .filter(|row| row["id"] == *id)
        .count()
}

/// 读面按想定过滤：带想定创建的观测只出现在该想定的 `?scenarioId=` 列表里，
/// 不出现在另一想定的列表里（页面不再各自手写想定过滤的前提）。
#[tokio::test]
async fn observation_list_is_scoped_by_scenario_query() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn_a = create_scenario(&pool, "C4D-SCN-TEST-OBS-SCOPE-A", None).await;
    let scn_b = create_scenario(&pool, "C4D-SCN-TEST-OBS-SCOPE-B", None).await;
    let h = hub();

    let (st, created) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/observations",
        Some(json!({
            "name": "归属想定 A 的上报",
            "scenarioId": scn_a.id.to_string(),
            "observed": [{"type": "target", "value": 3, "unit": "pcs"}],
        })),
    )
    .await;
    assert_eq!(st, 201, "{created}");

    assert_eq!(
        observation_hits_under_scenario(&pool, &h, scn_a.id, &created["id"]).await,
        1,
        "所属想定的列表必须包含该行"
    );
    assert_eq!(
        observation_hits_under_scenario(&pool, &h, scn_b.id, &created["id"]).await,
        0,
        "另一想定的列表不得包含该行（服务端按 scenarioId 过滤）"
    );

    purge(&pool).await;
}

/// 走平台通用更新（`crud_update`）与通用软删（`crud_delete`）的实体都要过坐标声明门：表有 dk 列而实体未声明
/// `DK_*` ⇒ fail-closed 400，路由形同虚设（此前测试只断言过「坏入参 ⇒ 400」，被同一状态码掩盖）。声明补齐后按行正常更新 / 软删。
#[tokio::test]
async fn generic_write_routes_work_for_every_entity() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let h = hub();
    let base = "/service/scenario-operations";
    let rename = json!({"comments": "坐标声明后更新"});

    let scenario = create_scenario(&pool, "C4D-SCN-TEST-DK", None).await;
    // 其余实体挂在另一个想定下
    let scn = create_scenario(&pool, "C4D-SCN-TEST-DK2", None).await;
    let kit = seed_issue_kit(&pool, &scn, "DK").await;
    let mission = draft_mission(&pool, &scn, &kit, "DK", false).await;
    let event = ScenarioEventRepository::from(pool.clone())
        .create(
            CreateScenarioEventRequest {
                code: Some("C4D-EVT-TEST-DK2".into()),
                name: Some("事件".into()),
                scenario_id: Some(scn.id.to_string()),
                event_type: Some("track".into()),
                occurred_at: Some(chrono::Utc::now().to_rfc3339()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("event");
    let task = ReconTaskRepository::from(pool.clone())
        .create(
            CreateReconTaskRequest {
                code: Some("C4D-RCN-TEST-DK".into()),
                name: Some("侦察任务".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("recon task");
    let requirement = insert_test_requirement(&pool, "C4D-REQ-TEST-DK", scn.id).await;
    let rows = [
        ("scenarios", scenario.id),
        ("targets", kit.target.id),
        ("scenario-events", event.id),
        ("recon-tasks", task.id),
        ("intel-products", kit.product.id),
        ("missions", mission.id),
        ("intel-requirements", requirement),
        ("exchanges", kit.exchange.id),
    ];

    // 通用更新：逐个实体记下状态码再整体断言（一眼看全哪些路由被门拦下）
    let mut updates = Vec::new();
    for (kind, id) in rows {
        let (st, body) = http(
            &pool,
            &h,
            Method::PUT,
            &format!("{base}/{kind}/{id}"),
            Some(rename.clone()),
        )
        .await;
        if st != 200 {
            eprintln!("{kind} PUT {st}: {body}");
        }
        updates.push((kind, st));
    }
    assert_eq!(
        updates,
        rows.map(|(kind, _)| (kind, 200)),
        "通用更新被坐标声明门拦下"
    );

    // 通用软删：有删除路由的四个实体
    let deletable = [
        ("scenarios", scenario.id),
        ("targets", kit.target.id),
        ("scenario-events", event.id),
        ("intel-requirements", requirement),
    ];
    let mut deletes = Vec::new();
    for (kind, id) in deletable {
        let st = http_status(
            &pool,
            &h,
            Method::DELETE,
            &format!("{base}/{kind}/{id}"),
            None,
        )
        .await;
        deletes.push((kind, st));
    }
    assert_eq!(
        deletes,
        deletable.map(|(kind, _)| (kind, 204)),
        "通用软删被坐标声明门拦下"
    );
    assert!(
        ScenarioRepository::from(pool.clone())
            .get(scenario.id)
            .await
            .expect("读径")
            .is_none(),
        "软删后读径不可见"
    );
    // 表名是编译期常量（按 kind 选静态 SQL，不拼字符串）
    for (kind, id, live) in [
        (
            "targets",
            kit.target.id,
            sqlx::query_as::<_, (i64,)>(
                r#"SELECT count(*) FROM isahl."zc_id_prod-material-made" WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(kit.target.id),
        ),
        (
            "scenario-events",
            event.id,
            sqlx::query_as::<_, (i64,)>(
                r#"SELECT count(*) FROM isahl."zc_id_even-log" WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(event.id),
        ),
        (
            "intel-requirements",
            requirement,
            sqlx::query_as::<_, (i64,)>(
                r#"SELECT count(*) FROM isahl."zc_id_mili-observation" WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(requirement),
        ),
    ] {
        assert_eq!(
            live.fetch_one(&pool).await.expect("软删行校验").0,
            0,
            "{kind} 软删后不再活跃（{id}）"
        );
    }

    purge(&pool).await;
    sqlx::query(r#"DELETE FROM isahl."zc_id_mili-observation" WHERE code LIKE 'C4D-REQ-TEST-DK%'"#)
        .execute(&pool)
        .await
        .expect("清理需求夹具");
}

// ═══════════════════ 坐标收敛种子（悬空坐标按声明 code 重解析）═══════════════

/// 坐标收敛种子，经 `include_str!` 原样执行（与种子链同一份文件）。
const COORDINATE_CONVERGENCE_SEED: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../../seed/seed-alioth-v-command-coordinate-convergence.sql"
));

/// 解析一组声明坐标为 `(scene, factor, function)`；任一缺失即失败（测试库字典必须齐全）。 */
async fn declared_coords(pool: &PgPool, coords: ontology_binding::Coords) -> (i64, i64, i64) {
    let (scene, factor, function) = ontology_binding::resolve(pool, coords)
        .await
        .expect("声明坐标解析");
    (
        scene.expect("scene"),
        factor.expect("factor"),
        function.expect("function"),
    )
}

type CoordinateRow = (
    Option<i64>,
    Option<i64>,
    Option<i64>,
    chrono::DateTime<chrono::Utc>,
);

/// 读一行的坐标三元组与 `updated_at`。表名静态选择（不拼 SQL）。 */
async fn coordinate_row(pool: &PgPool, table: &str, id: i64) -> CoordinateRow {
    let sql = match table {
        "plan" => {
            r#"SELECT dk_scene, dk_factor, dk_function, updated_at FROM isahl."zc_id_plan" WHERE id = $1"#
        }
        "target" => {
            r#"SELECT dk_scene, dk_factor, dk_function, updated_at FROM isahl."zc_id_prod-material-made" WHERE id = $1"#
        }
        "req" => {
            r#"SELECT dk_scene, dk_factor, dk_function, updated_at FROM isahl."zc_id_mili-observation" WHERE id = $1"#
        }
        "unit" => {
            r#"SELECT dk_scene, dk_factor, dk_function, updated_at FROM isahl."zc_id_mili-unit-friendly" WHERE id = $1"#
        }
        "position" => {
            r#"SELECT dk_scene, dk_factor, dk_function, updated_at FROM isahl."zc_id_subj-position" WHERE id = $1"#
        }
        "org" => {
            r#"SELECT dk_scene, dk_factor, dk_function, updated_at FROM isahl."zc_id_orga-non-banking-legal" WHERE id = $1"#
        }
        other => panic!("未知夹具表 {other}"),
    };
    sqlx::query_as(sql)
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("读坐标行")
}

/// 把一行的三个坐标列改成同一个不存在的 id（制造悬空）。 */
async fn dangle_coords(pool: &PgPool, table: &str, id: i64, absent: i64) {
    let sql = match table {
        "plan" => {
            r#"UPDATE isahl."zc_id_plan" SET dk_scene = $1, dk_factor = $1, dk_function = $1 WHERE id = $2"#
        }
        "target" => {
            r#"UPDATE isahl."zc_id_prod-material-made" SET dk_scene = $1, dk_factor = $1, dk_function = $1 WHERE id = $2"#
        }
        "req" => {
            r#"UPDATE isahl."zc_id_mili-observation" SET dk_scene = $1, dk_factor = $1, dk_function = $1 WHERE id = $2"#
        }
        "unit" => {
            r#"UPDATE isahl."zc_id_mili-unit-friendly" SET dk_scene = $1, dk_factor = $1, dk_function = $1 WHERE id = $2"#
        }
        "position" => {
            r#"UPDATE isahl."zc_id_subj-position" SET dk_scene = $1, dk_factor = $1, dk_function = $1 WHERE id = $2"#
        }
        "org" => {
            r#"UPDATE isahl."zc_id_orga-non-banking-legal" SET dk_scene = $1, dk_factor = $1, dk_function = $1 WHERE id = $2"#
        }
        other => panic!("未知夹具表 {other}"),
    };
    sqlx::query(sql)
        .bind(absent)
        .bind(id)
        .execute(pool)
        .await
        .expect("制造悬空坐标");
}

/// 想定叶表上的分区外对照行（非 `C4D-` 前缀）：场景码取另一行现存活跃行，职能 / 方向取声明坐标——三列都不悬空。 */
async fn seed_coordinate_control_row(pool: &PgPool) -> i64 {
    sqlx::query(r#"DELETE FROM isahl."zc_id_plan-mili-scenario" WHERE code = 'ZZ-DK-CONTROL'"#)
        .execute(pool)
        .await
        .expect("清理对照行");
    let (_, factor, function) = declared_coords(pool, C4D_COORD).await;
    let other_scene: i64 = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_scene" WHERE code <> 'CA' AND deleted_at IS NULL ORDER BY id LIMIT 1"#,
    )
    .fetch_one(pool)
    .await
    .expect("另一场景码");
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_plan-mili-scenario"
             (code, notice, comments, dk_scene, dk_factor, dk_function, created_by_id, updated_by_id)
           VALUES ('ZZ-DK-CONTROL', '坐标收敛对照行', '分区外行：坐标为现存活跃行，收敛种子不得改写',
                   $1, $2, $3, $4, $4) RETURNING id"#,
    )
    .bind(other_scene)
    .bind(factor)
    .bind(function)
    .bind(USER)
    .fetch_one(pool)
    .await
    .expect("插入对照行")
}

/// 坐标收敛种子只修悬空引用。
///
/// 写入种子按 code 判重 ⇒ 坐标只在首插时解析一次；字典换代（同 code 换 id）后既有行指向字典里已不存在的 id，
/// 重放不自愈，读模型的三码投影（`sceneCode` / `factorCode` / `functionCode`）随之变空、按轴过滤漏行。
/// 夹具：① 经服务创建后把坐标改成三张字典里都不存在的 id（悬空）——想定 / 目标 / 情报需求各一；
/// ② 坐标本就正确的想定；③ 分区外、坐标为现存活跃行的对照行。执行种子后只有 ① 被改写。
#[tokio::test]
async fn seed_coordinate_convergence_repairs_only_dangling_rows() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    // 上一次中途失败可能遗留需求夹具（purge 不覆盖该表）
    sqlx::query(
        r#"DELETE FROM isahl."zc_id_mili-observation" WHERE code LIKE 'C4D-REQ-TEST-DKD%'"#,
    )
    .execute(&pool)
    .await
    .expect("清理需求夹具");
    let control_id = seed_coordinate_control_row(&pool).await;

    let c4d = declared_coords(&pool, C4D_COORD).await;
    let req = declared_coords(&pool, C4D_REQ_COORD).await;
    assert_ne!(
        c4d.2, req.2,
        "两组声明坐标的方向码必须不同，否则测不出分区分流"
    );
    // 三张字典里都不存在的 id：取三者最小 id 再减一
    let absent: i64 = sqlx::query_scalar(
        r#"SELECT LEAST((SELECT COALESCE(MIN(id), 0) FROM isahl."zc_id_scene"),
                          (SELECT COALESCE(MIN(id), 0) FROM isahl."zc_id_factor"),
                          (SELECT COALESCE(MIN(id), 0) FROM isahl."zc_id_function")) - 1"#,
    )
    .fetch_one(&pool)
    .await
    .expect("不存在的 id");

    let dangling = create_scenario(&pool, "C4D-SCN-TEST-DKD", None).await;
    let intact = create_scenario(&pool, "C4D-SCN-TEST-DKI", None).await;
    let target = TargetRepository::from(pool.clone())
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-DKD".into()),
                name: Some("悬空坐标目标".into()),
                scenario_id: Some(dangling.id.to_string()),
                occurred_at: Some("2026-01-01T00:00:00+00:00".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("target");
    let requirement = insert_test_requirement(&pool, "C4D-REQ-TEST-DKD", dangling.id).await;

    dangle_coords(&pool, "plan", dangling.id, absent).await;
    dangle_coords(&pool, "target", target.id, absent).await;
    dangle_coords(&pool, "req", requirement, absent).await;
    // 缺陷形态先落在读模型上：三码投影变空
    let broken = TargetRepository::from(pool.clone())
        .get(target.id)
        .await
        .expect("读目标")
        .expect("目标行");
    assert_eq!(
        (
            broken.scene_code.clone(),
            broken.factor_code.clone(),
            broken.function_code.clone(),
        ),
        (None, None, None),
        "悬空坐标 ⇒ 读模型三码为空"
    );

    let before_intact = coordinate_row(&pool, "plan", intact.id).await;
    let before_control = coordinate_row(&pool, "plan", control_id).await;
    let before_dangling = coordinate_row(&pool, "plan", dangling.id).await;

    sqlx::raw_sql(COORDINATE_CONVERGENCE_SEED)
        .execute(&pool)
        .await
        .expect("执行坐标收敛种子");

    let c4d = (Some(c4d.0), Some(c4d.1), Some(c4d.2));
    let req = (Some(req.0), Some(req.1), Some(req.2));
    let fixed_plan = coordinate_row(&pool, "plan", dangling.id).await;
    assert_eq!(
        (fixed_plan.0, fixed_plan.1, fixed_plan.2),
        c4d,
        "悬空想定收敛到声明坐标"
    );
    assert_eq!(fixed_plan.3, before_dangling.3, "收敛不改 updated_at");
    let fixed_target = coordinate_row(&pool, "target", target.id).await;
    assert_eq!(
        (fixed_target.0, fixed_target.1, fixed_target.2),
        c4d,
        "悬空目标收敛到声明坐标"
    );
    let fixed_req = coordinate_row(&pool, "req", requirement).await;
    assert_eq!(
        (fixed_req.0, fixed_req.1, fixed_req.2),
        req,
        "情报需求分区收敛到设计·实例坐标，而不是 CA/FBD/↓_EX"
    );
    assert_eq!(
        coordinate_row(&pool, "plan", intact.id).await,
        before_intact,
        "坐标正确的行不动"
    );
    assert_eq!(
        coordinate_row(&pool, "plan", control_id).await,
        before_control,
        "分区外对照行不动"
    );

    let restored = TargetRepository::from(pool.clone())
        .get(target.id)
        .await
        .expect("读目标")
        .expect("目标行");
    assert_eq!(
        (
            restored.scene_code.as_deref(),
            restored.factor_code.as_deref(),
            restored.function_code.as_deref(),
        ),
        (Some("CA"), Some("FBD"), Some("↓_EX")),
        "读模型三码恢复"
    );

    // 幂等：收敛后想定分区已无悬空行 ⇒ 再执行一次无行可改
    let dangling_left: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_plan" r
            WHERE r.deleted_at IS NULL AND r.code LIKE 'C4D-%'
              AND (r.dk_scene IS NOT NULL
                   AND NOT EXISTS (SELECT 1 FROM isahl."zc_id_scene" d WHERE d.id = r.dk_scene AND d.deleted_at IS NULL))"#,
    )
    .fetch_one(&pool)
    .await
    .expect("剩余悬空行");
    assert_eq!(dangling_left, 0, "收敛后想定分区无悬空行");
    sqlx::raw_sql(COORDINATE_CONVERGENCE_SEED)
        .execute(&pool)
        .await
        .expect("再次执行坐标收敛种子");
    assert_eq!(
        coordinate_row(&pool, "plan", dangling.id).await,
        fixed_plan,
        "二次执行不改动已收敛的行"
    );
    assert_eq!(
        coordinate_row(&pool, "plan", control_id).await,
        before_control,
        "二次执行仍不动分区外对照行"
    );

    purge(&pool).await;
    sqlx::query(
        r#"DELETE FROM isahl."zc_id_mili-observation" WHERE code LIKE 'C4D-REQ-TEST-DKD%'"#,
    )
    .execute(&pool)
    .await
    .expect("清理需求夹具");
    sqlx::query(r#"DELETE FROM isahl."zc_id_plan-mili-scenario" WHERE id = $1"#)
        .bind(control_id)
        .execute(&pool)
        .await
        .expect("清理对照行");
}

/// 参照表的声明坐标取决于写入它的种子：作战单元 `CM/FBK/↓_MB`、系统主体 `TX/FJA/↓_GG`、`C4D-POST-` 岗位
/// `CA/FBD/↓_EX`，同一张岗位表里两组并存。夹具：作战单元、两条岗位、系统主体各一行坐标悬空 ⇒ 各自收敛到所属那组。
#[tokio::test]
async fn seed_coordinate_convergence_covers_reference_tables() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    let c4d = declared_coords(&pool, C4D_COORD).await;
    let mil = declared_coords(&pool, ("CM", "FBK", "↓_MB")).await;
    let subj = declared_coords(&pool, ("TX", "FJA", "↓_GG")).await;
    assert_ne!(
        mil.0, c4d.0,
        "作战单元与想定实体的场景码必须不同，否则测不出分组"
    );
    assert_ne!(
        subj.0, c4d.0,
        "系统主体与想定实体的场景码必须不同，否则测不出分组"
    );
    // 三张字典里都不存在的 id：取三者最小 id 再减一
    let absent: i64 = sqlx::query_scalar(
        r#"SELECT LEAST((SELECT COALESCE(MIN(id), 0) FROM isahl."zc_id_scene"),
                          (SELECT COALESCE(MIN(id), 0) FROM isahl."zc_id_factor"),
                          (SELECT COALESCE(MIN(id), 0) FROM isahl."zc_id_function")) - 1"#,
    )
    .fetch_one(&pool)
    .await
    .expect("不存在的 id");

    let cleanup = [
        r#"DELETE FROM isahl."zc_id_mili-unit-friendly" WHERE code = 'ZY-TEST-DK'"#,
        r#"DELETE FROM isahl."zc_id_subj-position" WHERE code IN ('C4D-POST-TEST-DK', 'POST-AUTO-TEST-DK')"#,
    ];
    for sql in cleanup {
        sqlx::query(sql)
            .execute(&pool)
            .await
            .expect("清理上次遗留的夹具");
    }
    let unit: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_mili-unit-friendly"
             (code, notice, comments, created_by_id, updated_by_id, dk_scene, dk_factor, dk_function)
           VALUES ('ZY-TEST-DK', '坐标收敛夹具单元', '夹具', $1, $1, $2, $3, $4) RETURNING id"#,
    )
    .bind(USER)
    .bind(mil.0)
    .bind(mil.1)
    .bind(mil.2)
    .fetch_one(&pool)
    .await
    .expect("插入作战单元夹具");
    let post_c4d: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_subj-position" (code, notice, comments, dk_scene, dk_factor, dk_function)
           VALUES ('C4D-POST-TEST-DK', '想定岗位夹具', '夹具', $1, $2, $3) RETURNING id"#,
    )
    .bind(c4d.0)
    .bind(c4d.1)
    .bind(c4d.2)
    .fetch_one(&pool)
    .await
    .expect("插入想定岗位夹具");
    let post_auto: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_subj-position" (code, notice, comments, dk_scene, dk_factor, dk_function)
           VALUES ('POST-AUTO-TEST-DK', '默认岗位夹具', '夹具', $1, $2, $3) RETURNING id"#,
    )
    .bind(subj.0)
    .bind(subj.1)
    .bind(subj.2)
    .fetch_one(&pool)
    .await
    .expect("插入默认岗位夹具");
    // 系统主体：收敛条目只认种子里的那一个 code——测试库已有该行就用它（结束不删），没有才补一行
    let mut org_inserted = false;
    let org: i64 = match sqlx::query_scalar::<_, i64>(
        r#"SELECT id FROM isahl."zc_id_orga-non-banking-legal"
            WHERE code = '91330106098782628F' AND deleted_at IS NULL LIMIT 1"#,
    )
    .fetch_optional(&pool)
    .await
    .expect("查系统主体")
    {
        Some(id) => id,
        None => {
            org_inserted = true;
            sqlx::query_scalar(
                r#"INSERT INTO isahl."zc_id_orga-non-banking-legal"
                     (code, notice, created_by_id, updated_by_id, dk_scene, dk_factor, dk_function)
                   VALUES ('91330106098782628F', '坐标收敛夹具主体', $1, $1, $2, $3, $4) RETURNING id"#,
            )
            .bind(USER)
            .bind(subj.0)
            .bind(subj.1)
            .bind(subj.2)
            .fetch_one(&pool)
            .await
            .expect("插入系统主体夹具")
        }
    };

    for (table, id) in [
        ("unit", unit),
        ("position", post_c4d),
        ("position", post_auto),
        ("org", org),
    ] {
        dangle_coords(&pool, table, id, absent).await;
    }

    sqlx::raw_sql(COORDINATE_CONVERGENCE_SEED)
        .execute(&pool)
        .await
        .expect("执行坐标收敛种子");

    let triple = |v: (i64, i64, i64)| (Some(v.0), Some(v.1), Some(v.2));
    let got = coordinate_row(&pool, "unit", unit).await;
    assert_eq!(
        (got.0, got.1, got.2),
        triple(mil),
        "作战单元收敛到 CM/FBK/↓_MB"
    );
    let got = coordinate_row(&pool, "position", post_c4d).await;
    assert_eq!(
        (got.0, got.1, got.2),
        triple(c4d),
        "C4D-POST- 岗位收敛到 CA/FBD/↓_EX"
    );
    let got = coordinate_row(&pool, "position", post_auto).await;
    assert_eq!(
        (got.0, got.1, got.2),
        triple(subj),
        "POST-AUTO- 岗位收敛到 TX/FJA/↓_GG"
    );
    let got = coordinate_row(&pool, "org", org).await;
    assert_eq!(
        (got.0, got.1, got.2),
        triple(subj),
        "系统主体收敛到 TX/FJA/↓_GG"
    );

    for sql in cleanup {
        sqlx::query(sql).execute(&pool).await.expect("清理夹具");
    }
    if org_inserted {
        sqlx::query(r#"DELETE FROM isahl."zc_id_orga-non-banking-legal" WHERE id = $1"#)
            .bind(org)
            .execute(&pool)
            .await
            .expect("清理系统主体夹具");
    }
}

// ═══════════════════════ IntelRequirement（2.1） ═══════════════════════════

#[tokio::test]
async fn intel_requirement_crud_projection_and_delete_reference_guard() {
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    for sql in [
        r#"DELETE FROM isahl."zc_id_task-commission" WHERE code LIKE 'C4D-RCN-TEST-REQ%'"#,
        r#"DELETE FROM isahl."zc_id_prod-conclusion" WHERE code LIKE 'C4D-INT-TEST-REQ%'"#,
        r#"DELETE FROM isahl."zc_id_mili-observation" WHERE code LIKE 'C4D-REQ-TEST%'"#,
    ] {
        sqlx::query(sql)
            .execute(&pool)
            .await
            .expect("清理情报需求夹具");
    }
    let scenario = create_scenario(&pool, "C4D-SCN-TEST-REQ", None).await;

    let created = create_intel_requirement(
        &pool,
        &CreateIntelRequirementRequest {
            code: Some("C4D-REQ-TEST-1".into()),
            name: Some("PIR 测试".into()),
            comments: Some("需求投影".into()),
            scenario_id: Some(scenario.id.to_string()),
            priority: Some("high".into()),
            eei: Some(vec!["EEI-1".into()]),
            ..Default::default()
        },
        USER,
    )
    .await
    .expect("创建情报需求");

    assert_eq!(created.code.as_deref(), Some("C4D-REQ-TEST-1"));
    assert_eq!(created.scenario_id, Some(scenario.id.to_string()));
    assert_eq!(created.function_code.as_deref(), Some("↑_IQ"));
    assert_eq!(created.form.as_deref(), Some("设计"));
    assert_eq!(created.mode.as_deref(), Some("实例"));

    let listed = list_intel_requirements(
        &pool,
        Some(scenario.id.to_string()),
        Some("PIR".into()),
        (None, None, Some("↑_IQ".into())),
        None,
        1,
        50,
    )
    .await
    .expect("列表情报需求");
    assert!(listed.items.iter().any(|item| item.id == created.id));

    let repo = IntelRequirementRepository::from(pool.clone());
    let updated = repo
        .update(
            created.id,
            UpdateIntelRequirementRequest {
                name: Some("PIR 测试改名".into()),
                priority: Some("low".into()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("更新情报需求")
        .expect("更新返回行");
    assert_eq!(updated.code.as_deref(), Some("C4D-REQ-TEST-1"));
    assert_eq!(updated.name.as_deref(), Some("PIR 测试改名"));
    assert_eq!(updated.priority.as_deref(), Some("low"));
    assert_eq!(
        updated.status, None,
        "无 lifecycle 桥 ⇒ status 为空（只读投影）"
    );

    let (scene, factor, function) = ontology_binding::resolve(&pool, C4D_COORD)
        .await
        .expect("任务坐标解析");
    let task_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_task-commission" (code, notice, timeline, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, 'req-linked task', jsonb_build_object('c4d', jsonb_build_object('requirementId', $2::text, 'scenarioId', $3::text)), $4, $5, $6, $7) RETURNING id"#,
    )
    .bind("C4D-RCN-TEST-REQ-1")
    .bind(created.id)
    .bind(scenario.id)
    .bind(scene.expect("scene"))
    .bind(factor.expect("factor"))
    .bind(function.expect("function"))
    .bind(USER)
    .fetch_one(&pool)
    .await
    .expect("插入引用任务");
    // 产品经 `requirementIds` 引用需求：详情读模型（requirement_links）必须反查到产品
    // （回归：`->>` 取 text 与 jsonb 比较曾使需求详情恒 500）。
    let product_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_prod-conclusion" (code, notice, timeline, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ('C4D-INT-TEST-REQ-1', 'req-linked product', jsonb_build_object('c4d', jsonb_build_object('requirementIds', jsonb_build_array($1::text), 'scenarioId', $2::text)), $3, $4, $5, $6) RETURNING id"#,
    )
    .bind(created.id.to_string())
    .bind(scenario.id.to_string())
    .bind(scene.expect("scene"))
    .bind(factor.expect("factor"))
    .bind(function.expect("function"))
    .bind(USER)
    .fetch_one(&pool)
    .await
    .expect("插入引用产品");
    let links = requirement_links(&pool, created.id)
        .await
        .expect("需求关联读模型");
    assert_eq!(links.task_ids, vec![task_id.to_string()]);
    assert_eq!(links.product_ids, vec![product_id.to_string()]);
    assert_eq!(
        intel_requirement_reference_counts(&pool, created.id)
            .await
            .expect("引用计数含产品"),
        (1, 1)
    );

    sqlx::query(r#"DELETE FROM isahl."zc_id_task-commission" WHERE id = $1"#)
        .bind(task_id)
        .execute(&pool)
        .await
        .expect("清理引用任务");
    sqlx::query(r#"DELETE FROM isahl."zc_id_prod-conclusion" WHERE id = $1"#)
        .bind(product_id)
        .execute(&pool)
        .await
        .expect("清理引用产品");
    assert_eq!(
        intel_requirement_reference_counts(&pool, created.id)
            .await
            .expect("引用计数清零"),
        (0, 0)
    );

    repo.delete(created.id, USER).await.expect("软删除");
    assert!(repo.get(created.id).await.expect("删除后读取").is_none());
    sqlx::query(r#"DELETE FROM isahl."zc_id_mili-observation" WHERE code LIKE 'C4D-REQ-TEST%'"#)
        .execute(&pool)
        .await
        .expect("清理");
}

// ═══════════════════════ 需求引用（2.3） ═══════════════════════════════════

async fn insert_test_requirement(pool: &PgPool, code: &str, scenario_id: i64) -> i64 {
    let (scene, factor, function) = ontology_binding::resolve(pool, C4D_REQ_COORD)
        .await
        .expect("需求坐标解析");
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_mili-observation" (code, notice, timeline, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, '2.3 requirement', jsonb_build_object('c4d', jsonb_build_object('scenarioId', $2::text, 'priority', 'high')), $3, $4, $5, $6) RETURNING id"#,
    )
    .bind(code)
    .bind(scenario_id)
    .bind(scene.expect("scene"))
    .bind(factor.expect("factor"))
    .bind(function.expect("function"))
    .bind(USER)
    .fetch_one(pool)
    .await
    .expect("插入需求夹具")
}

#[tokio::test]
async fn mission_annotations_round_trip_and_validation() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-ANN", None).await;
    let mission = MissionRepository::from(pool.clone())
        .create(
            CreateMissionRequest {
                code: Some("C4D-MSN-TEST-ANN".into()),
                notice: Some("意图标注任务".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("创建任务");
    let h = hub();
    let uri = format!(
        "/service/scenario-operations/missions/{}/annotations",
        mission.id
    );
    let updated_before = MissionRepository::from(pool.clone())
        .get(mission.id)
        .await
        .unwrap()
        .unwrap()
        .updated_at;
    let payload = json!([
        {"id": "a1", "kind": "arrow", "points": [{"x": 10.0, "y": 20.0}, {"x": 30.0, "y": 40.0}], "text": "main effort"},
        {"id": "f1", "kind": "freehand", "points": [{"x": 1.0, "y": 2.0}, {"x": 3.0, "y": 4.0}]},
        {"id": "r1", "kind": "area", "points": [{"x": 50.0, "y": 60.0}, {"x": 90.0, "y": 120.0}]},
        {"id": "t1", "kind": "text", "points": [{"x": 70.0, "y": 80.0}], "text": "hold"}
    ]);

    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        &uri,
        Some(json!({"annotations": payload})),
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["missionId"], mission.id.to_string(), "{body}");
    assert_eq!(body["annotations"], payload, "{body}");

    // 列表/详情读回同一组标注。
    let reloaded = MissionRepository::from(pool.clone())
        .get(mission.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.annotations.clone().expect("读回标注"), payload);
    assert_eq!(
        reloaded.updated_at, updated_before,
        "标注是非依据覆盖，不得推进任务 basisVersion（updated_at）"
    );
    let (st, list) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/missions?scenario_id={}&page_size=100",
            scn.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{list}");
    let listed = list["data"]["items"]
        .as_array()
        .expect("任务列表")
        .iter()
        .find(|row| row["id"].as_str().and_then(|v| v.parse::<i64>().ok()) == Some(mission.id))
        .expect("列表含测试任务");
    assert_eq!(listed["annotations"], payload, "{list}");

    // 形状非法 ⇒ 400，且已存标注不变。
    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        &uri,
        Some(json!({"annotations": [
            {"id": "bad", "kind": "missile", "points": [{"x": 0, "y": 0}]}
        ]})),
    )
    .await;
    assert_eq!(st, 400, "{body}");
    let unchanged = MissionRepository::from(pool.clone())
        .get(mission.id)
        .await
        .unwrap()
        .unwrap()
        .annotations
        .expect("标注仍在");
    assert_eq!(unchanged, payload);

    let events: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_even-log" WHERE code = 'C4D-DEV' AND deleted_at IS NULL
            AND notice = 'Alioth.scenario-operations.mission.annotations-updated'
            AND timeline->'c4d'->>'entityId' = $1"#,
    )
    .bind(mission.id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(events >= 1, "缺少 annotations-updated 事件");
    purge(&pool).await;
}

#[tokio::test]
async fn scenario_guidance_overwrites_and_projects() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-GUI", None).await;
    let target = TargetRepository::from(pool.clone())
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-GUI".into()),
                name: Some("指引目标".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("创建指引目标");
    let h = hub();
    let uri = format!("/service/scenario-operations/scenarios/{}/guidance", scn.id);

    let (st, body) = http(&pool, &h, Method::GET, &uri, None).await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["scenarioId"], scn.id.to_string());
    assert_eq!(body["guidance"], serde_json::Value::Null);

    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        &uri,
        Some(json!({"text": "  沿河谷向北推进  ", "targetId": target.id.to_string()})),
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["guidance"]["text"], "沿河谷向北推进");
    assert_eq!(body["guidance"]["targetId"], target.id.to_string());
    assert_eq!(body["guidance"]["updatedBy"], format!("user:{USER}"));
    assert!(body["guidance"]["updatedAt"].as_str().is_some());

    let (_, body) = http(&pool, &h, Method::GET, &uri, None).await;
    assert_eq!(body["guidance"]["text"], "沿河谷向北推进");

    // 想定详情/列表 DTO 直接携带 guidance（座位从 GET /scenarios 读取同一份）。
    let projected = ScenarioRepository::from(pool.clone())
        .get(scn.id)
        .await
        .expect("读想定")
        .expect("想定存在");
    assert_eq!(
        projected.guidance.as_ref().expect("DTO 投影 guidance")["text"],
        "沿河谷向北推进"
    );

    // 覆盖语义：第二次 PUT 整份替换（targetId 归 null，不保留旧值）。
    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        &uri,
        Some(json!({"text": "改向据守"})),
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["guidance"]["text"], "改向据守");
    assert!(body["guidance"]["targetId"].is_null());

    // 跨想定目标拒绝：想定 B 的目标不能写入想定 A，且已存指引与领域事件都不变。
    let scn_b = create_scenario(&pool, "C4D-SCN-TEST-GUI-B", None).await;
    let target_b = TargetRepository::from(pool.clone())
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-GUI-B".into()),
                name: Some("B 想定目标".into()),
                scenario_id: Some(scn_b.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("创建 B 想定目标");
    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        &uri,
        Some(json!({"text": "越界目标", "targetId": target_b.id.to_string()})),
    )
    .await;
    assert_eq!(st, 400, "跨想定 targetId 必须 400：{body}");
    let (_, body) = http(&pool, &h, Method::GET, &uri, None).await;
    assert_eq!(body["guidance"]["text"], "改向据守", "失败路径不得改存指引");
    assert!(
        body["guidance"]["targetId"].is_null(),
        "失败路径不得写入跨想定 targetId"
    );
    let events: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_even-log" WHERE code = 'C4D-DEV' AND deleted_at IS NULL
            AND notice = 'Alioth.scenario-operations.scenario.guidance-updated'
            AND timeline->'c4d'->>'entityId' = $1"#,
    )
    .bind(scn.id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(events, 2, "跨想定失败不得新增 guidance-updated 事件");

    // 校验：空文本 / 不存在 targetId / 不存在想定（含未知想定 + 跨想定目标仍优先 404）。
    let (st, _) = http(&pool, &h, Method::PUT, &uri, Some(json!({"text": "   "}))).await;
    assert_eq!(st, 400);
    let (st, _) = http(
        &pool,
        &h,
        Method::PUT,
        &uri,
        Some(json!({"text": "x", "targetId": "999999999"})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, _) = http(
        &pool,
        &h,
        Method::PUT,
        "/service/scenario-operations/scenarios/999999999/guidance",
        Some(json!({"text": "x"})),
    )
    .await;
    assert_eq!(st, 404);
    let (st, _) = http(
        &pool,
        &h,
        Method::PUT,
        "/service/scenario-operations/scenarios/999999999/guidance",
        Some(json!({"text": "x", "targetId": target_b.id.to_string()})),
    )
    .await;
    assert_eq!(st, 404, "未知想定必须优先返回 404，而非目标归属 400");

    // 同想定目标仍然被接受并保留 targetId。
    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        &uri,
        Some(json!({"text": "守住北桥", "targetId": target.id.to_string()})),
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["guidance"]["text"], "守住北桥");
    assert_eq!(body["guidance"]["targetId"], target.id.to_string());

    let events: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_even-log" WHERE code = 'C4D-DEV' AND deleted_at IS NULL
            AND notice = 'Alioth.scenario-operations.scenario.guidance-updated'
            AND timeline->'c4d'->>'entityId' = $1"#,
    )
    .bind(scn.id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(events, 3, "三次成功 PUT 各一条 guidance-updated 事件");
    purge(&pool).await;
}

#[tokio::test]
async fn recon_tasks_list_filters_by_scenario_and_paginates() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn_a = create_scenario(&pool, "C4D-SCN-TEST-RCN-A", None).await;
    let scn_b = create_scenario(&pool, "C4D-SCN-TEST-RCN-B", None).await;
    let repo = ReconTaskRepository::from(pool.clone());
    let mut phase_a = Vec::new();
    for (code, name) in [
        ("C4D-RCN-TEST-RCN-A1", "A1"),
        ("C4D-RCN-TEST-RCN-A2", "A2"),
        ("C4D-RCN-TEST-RCN-A3", "A3"),
    ] {
        let task = repo
            .create(
                CreateReconTaskRequest {
                    code: Some(code.into()),
                    name: Some(name.into()),
                    scenario_id: Some(scn_a.id.to_string()),
                    ..Default::default()
                },
                USER,
            )
            .await
            .expect("A 侦察任务");
        phase_a.push(task.id);
    }
    let task_b = repo
        .create(
            CreateReconTaskRequest {
                code: Some("C4D-RCN-TEST-RCN-B1".into()),
                name: Some("B1".into()),
                scenario_id: Some(scn_b.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .expect("B 侦察任务");

    let h = hub();
    let scn_a_text = scn_a.id.to_string();
    let task_b_text = task_b.id.to_string();
    let phase_a_text: Vec<String> = phase_a.iter().map(ToString::to_string).collect();
    // 想定 A 仅返回 A 任务，DTO 暴露 scenarioId，分页 total 正确。
    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/recon-tasks?scenarioId={}&page=1&pageSize=2",
            scn_a.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["data"]["total"], 3, "{body}");
    assert_eq!(body["data"]["page"], 1);
    assert_eq!(body["data"]["pageSize"], 2);
    assert_eq!(body["data"]["items"].as_array().map(Vec::len), Some(2));
    for row in body["data"]["items"].as_array().expect("items") {
        assert_eq!(row["scenarioId"], scn_a_text);
        assert!(row["id"]
            .as_str()
            .is_some_and(|id| phase_a_text.iter().any(|expected| expected == id)));
    }

    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/recon-tasks?scenarioId={}&page=2&pageSize=2",
            scn_a.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["data"]["total"], 3, "{body}");
    assert_eq!(body["data"]["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["data"]["items"][0]["scenarioId"], scn_a_text);

    // 大页取全：只有 A 的三条，不混入 B。
    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        &format!(
            "/service/scenario-operations/recon-tasks?scenarioId={}&pageSize=200",
            scn_a.id
        ),
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let rows = body["data"]["items"].as_array().expect("items");
    assert_eq!(rows.len(), 3, "{body}");
    assert!(rows
        .iter()
        .all(|row| row["scenarioId"].as_str() == Some(scn_a_text.as_str())));
    assert!(rows
        .iter()
        .all(|row| row["id"].as_str() != Some(task_b_text.as_str())));

    // 未携带 scenarioId：返回所有可见任务（A 与 B 都在），且 pageSize 超上限被 clamp 到 200。
    let (st, body) = http(
        &pool,
        &h,
        Method::GET,
        "/service/scenario-operations/recon-tasks?pageSize=500",
        None,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["data"]["pageSize"], 200, "单页上限 clamp 到 200");
    let all_ids: Vec<String> = body["data"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|row| row["id"].as_str().map(str::to_string))
        .collect();
    assert!(all_ids.contains(&task_b.id.to_string()), "{body}");
    for id in &phase_a {
        assert!(all_ids.contains(&id.to_string()), "{body}");
    }
    let total = body["data"]["total"].as_i64().expect("total");
    assert!(total >= 4, "未携带 scenarioId 返回全部可见：{body}");
    assert_eq!(
        body["data"]["totalPages"].as_i64(),
        Some((total + 199) / 200),
        "totalPages 与 total/上限一致"
    );
    purge(&pool).await;
}

// ═══════════════ 回执写径（收尾 fix-v-command-receipt-auth-resource） ═══════════════

/// 回执夹具的持久化行数：`(回执日志行, 回执桥行, 领域事件行)`。
async fn receipt_rows(pool: &PgPool, scn: &Scenario, mission_id: i64) -> (i64, i64, i64) {
    let receipts: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-RCPT' AND deleted_at IS NULL AND timeline->'c4d'->>'scenarioId' = $1"#,
    )
    .bind(scn.id.to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    let bridges: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_operation_rr_event"
            WHERE code = 'C4D-LNK' AND deleted_at IS NULL AND ref_left = $1"#,
    )
    .bind(mission_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let events: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-DEV' AND deleted_at IS NULL AND timeline->'c4d'->>'scenarioId' = $1"#,
    )
    .bind(scn.id.to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    (receipts, bridges, events)
}

#[tokio::test]
async fn mission_receipt_collection_route_appends_and_validates() {
    use actix_web::http::Method;

    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-RCPT", None).await;
    let h = hub();

    // 夹具任务不做状态迁移：回执写径不以任务处于 executing 为前置。
    let (st, mission) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/missions",
        Some(json!({
            "code": "C4D-MSN-TEST-RCPT",
            "notice": "回执写径夹具任务",
            "scenarioId": scn.id.to_string(),
        })),
    )
    .await;
    assert_eq!(st, 201, "{mission}");
    let mission_id = mission["id"].as_str().expect("string id").to_string();
    assert_ne!(mission["status"], "executing", "夹具任务不得处于 executing");
    let mid = mission_id.parse::<i64>().expect("numeric mission id");
    let list_uri = format!("/service/scenario-operations/missions/{mission_id}/receipts");
    let collection = "/service/scenario-operations/mission-receipts";

    let (st, listed) = http(&pool, &h, Method::GET, &list_uri, None).await;
    assert_eq!(st, 200, "{listed}");
    assert_eq!(listed["data"].as_array().map(|rows| rows.len()), Some(0));
    // 基线：创建夹具任务本身登记一条领域事件（mission created），事件数一律断言增量。
    let base = receipt_rows(&pool, &scn, mid).await;
    assert_eq!((base.0, base.1), (0, 0), "夹具任务不得带既有回执");

    // 缺 missionId / 缺 receiptKind / missionId 非数字 ⇒ 400；任务不存在 ⇒ 404；均不落库。
    for (label, body, expected) in [
        ("缺 missionId", json!({"receiptKind": "acknowledged"}), 400),
        (
            "缺 receiptKind",
            json!({"missionId": mission_id.as_str()}),
            400,
        ),
        (
            "missionId 非数字",
            json!({"missionId": "abc", "receiptKind": "acknowledged"}),
            400,
        ),
        (
            "任务不存在",
            json!({"missionId": "999999999", "receiptKind": "acknowledged"}),
            404,
        ),
    ] {
        let (st, rejected) = http(&pool, &h, Method::POST, collection, Some(body)).await;
        assert_eq!(st, expected, "{label}：{rejected}");
    }
    assert_eq!(
        receipt_rows(&pool, &scn, mid).await,
        base,
        "被拒的回执不得落库"
    );

    // 合法 ⇒ 201；服务端不校验回执种类顺序（先 executed 后 acknowledged 均 201）。
    let (st, first) = http(
        &pool,
        &h,
        Method::POST,
        collection,
        Some(json!({
            "missionId": mission_id.as_str(),
            "receiptKind": "executed",
            "note": "火力突击完成",
        })),
    )
    .await;
    assert_eq!(st, 201, "{first}");
    assert_eq!(first["missionId"], mission_id.as_str());
    assert_eq!(first["receiptKind"], "executed");
    assert_eq!(first["actorId"], format!("user:{USER}"));
    let first_id = first["id"].as_str().expect("string id").to_string();
    let (st, second) = http(
        &pool,
        &h,
        Method::POST,
        collection,
        Some(json!({"missionId": mission_id.as_str(), "receiptKind": "acknowledged"})),
    )
    .await;
    assert_eq!(st, 201, "{second}");
    assert_eq!(
        receipt_rows(&pool, &scn, mid).await,
        (2, 2, base.2 + 2),
        "每条回执一行日志、一行桥、一行事件"
    );

    // 读回：经任务回执列表两条都能读到。列表按 id 排序，而日志 id 由 `gen_next_zuid()` 生成、
    // 不保证时间序，所以这里不断言顺序。
    let (st, listed) = http(&pool, &h, Method::GET, &list_uri, None).await;
    assert_eq!(st, 200, "{listed}");
    let rows = listed["data"].as_array().expect("data array");
    let mut kinds: Vec<&str> = rows
        .iter()
        .map(|r| r["receiptKind"].as_str().expect("receiptKind"))
        .collect();
    kinds.sort_unstable();
    assert_eq!(kinds, ["acknowledged", "executed"]);
    let first_row = rows
        .iter()
        .find(|r| r["id"] == first_id.as_str())
        .expect("首条回执可按 id 读回");
    assert_eq!(first_row["note"], "火力突击完成");
    assert_eq!(first_row["actorId"], format!("user:{USER}"));
    let second_row = rows
        .iter()
        .find(|r| r["receiptKind"] == "acknowledged")
        .expect("第二条回执");
    assert!(second_row["note"].is_null());

    // 旧 `POST /missions/{id}/receipts` 复用同一回执写径。
    let (st, legacy) = http(
        &pool,
        &h,
        Method::POST,
        &list_uri,
        Some(json!({"receiptKind": "executed"})),
    )
    .await;
    assert_eq!(st, 201, "{legacy}");
    assert_eq!(legacy["missionId"], mission_id.as_str());
    assert_eq!(receipt_rows(&pool, &scn, mid).await, (3, 3, base.2 + 3));

    // 夹具收场：purge 清回执 / 事件 / 任务 / 想定；桥表无外键，按任务 id 显式清。
    purge(&pool).await;
    sqlx::query(
        r#"DELETE FROM isahl."zc_id_operation_rr_event" WHERE code = 'C4D-LNK' AND ref_left = $1"#,
    )
    .bind(mid)
    .execute(&pool)
    .await
    .expect("清理回执桥夹具");
    assert_eq!(
        receipt_rows(&pool, &scn, mid).await,
        (0, 0, 0),
        "回执夹具必须清干净"
    );
}

// ═══════════════ 二阶段后端：任务 CRUD / 幂等 / 共享控制（add-v-command-command-loop） ═══════════════

async fn http_as(
    pool: &PgPool,
    hub: &EventHub,
    user_id: i64,
    method: actix_web::http::Method,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    use actix_web::{dev::Service as _, test as httptest, web, App, HttpMessage};
    let ctx = common::context::RequestContext::with_username(
        user_id,
        format!("actor{user_id}@test.local"),
        "read",
    );
    let hub = hub.clone();
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(hub))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_scenario_operations::register_service_routes),
    )
    .await;
    let mut req = httptest::TestRequest::default().method(method).uri(uri);
    if let Some(b) = body {
        req = req.set_json(b);
    }
    let resp = httptest::call_service(&app, req.to_request()).await;
    let status = resp.status().as_u16();
    let value = httptest::read_body_json(resp).await;
    (status, value)
}

async fn event_count(pool: &PgPool, notice: &str, entity_id: &str) -> i64 {
    sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-DEV' AND deleted_at IS NULL
              AND notice = $1 AND timeline->'c4d'->>'entityId' = $2"#,
    )
    .bind(notice)
    .bind(entity_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn mission_crud_delete_soft_deletes_with_anchor_and_event() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-MSNCRUD", None).await;
    let h = hub();
    let (st, mission) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/missions",
        Some(json!({
            "code": "C4D-MSN-TEST-MSNCRUD",
            "notice": "可撤回任务",
            "scenarioId": scn.id.to_string(),
        })),
    )
    .await;
    assert_eq!(st, 201, "{mission}");
    let mid: i64 = mission["id"].as_str().expect("string id").parse().unwrap();

    // create_mission 必须登记行级 NGAC 锚点。
    let anchors: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl_auth.ngac_object_attribute
            WHERE resource_type = 'missions' AND fk_resource = $1 AND deleted_at IS NULL"#,
    )
    .bind(mid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(anchors, 1, "create_mission 必须登记行级 NGAC 锚点");

    // 新任务不扇出行级 association；行级 OA 挂到 missions 集合 OA 下，经祖先闭包继承集合角色矩阵。
    let collection_id: i64 = sqlx::query_scalar(
        r#"SELECT id FROM isahl_auth.ngac_object_attribute
            WHERE resource_type = 'missions' AND fk_resource = 0 AND deleted_at IS NULL
            LIMIT 1"#,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let ancestors: Vec<i64> = sqlx::query_scalar(
        r#"SELECT COALESCE(ancestor_ids, '{}'::bigint[])
             FROM isahl_auth.ngac_object_attribute
            WHERE resource_type = 'missions' AND fk_resource = $1 AND deleted_at IS NULL"#,
    )
    .bind(mid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        ancestors.contains(&collection_id),
        "新任务行级 OA 必须挂接到 missions 集合 OA: {ancestors:?} / {collection_id}"
    );
    let row_associations: i64 = sqlx::query_scalar(
        r#"SELECT count(*)
             FROM isahl_auth.ngac_association a
             JOIN isahl_auth.ngac_object_attribute oa ON oa.id = a.fk_object_attribute
            WHERE oa.resource_type = 'missions' AND oa.fk_resource = $1
              AND a.deleted_at IS NULL"#,
    )
    .bind(mid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row_associations, 0,
        "新任务不得物化行级 association（集合授权经 OA 层级继承）"
    );

    // PUT 普通字段（含 status 投影）不冻结。
    let uri = format!("/service/scenario-operations/missions/{mid}");
    let (st, updated) = http(
        &pool,
        &h,
        Method::PUT,
        &uri,
        Some(json!({
            "notice": "已分派任务",
            "assignedUserId": "user:2",
            "status": "executing",
        })),
    )
    .await;
    assert_eq!(st, 200, "{updated}");
    assert_eq!(updated["data"]["assignedUserId"], "user:2");
    assert_eq!(updated["data"]["notice"], "已分派任务");

    // checks / transitions / ooda 路由不存在（404/405）。
    for (m, path) in [
        (Method::GET, format!("{uri}/checks")),
        (Method::POST, format!("{uri}/transitions")),
        (Method::GET, format!("{uri}/ooda")),
    ] {
        let st = http_status(&pool, &h, m, &path, None).await;
        assert!(matches!(st, 404 | 405), "{path} 状态码 {st}");
    }

    // DELETE 走通用软删：行保留、deleted_at 置位、读径不可见、发布 mission.deleted。
    let st = http_status(&pool, &h, Method::DELETE, &uri, None).await;
    assert!(matches!(st, 200 | 204), "DELETE 状态码 {st}");
    let soft_deleted: bool = sqlx::query_scalar(
        r#"SELECT deleted_at IS NOT NULL FROM isahl."zc_id_oper-action_prj" WHERE id = $1"#,
    )
    .bind(mid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(soft_deleted, "撤回必须是软删而非物理删除");
    let st = http_status(&pool, &h, Method::GET, &uri, None).await;
    assert_eq!(st, 404, "软删后读径不再返回");
    assert_eq!(
        event_count(
            &pool,
            "Alioth.scenario-operations.mission.deleted",
            &mid.to_string()
        )
        .await,
        1,
        "撤回发布 mission.deleted 领域事件"
    );

    sqlx::query(
        r#"DELETE FROM isahl_auth.ngac_object_attribute
            WHERE resource_type = 'missions' AND fk_resource = $1"#,
    )
    .bind(mid)
    .execute(&pool)
    .await
    .ok();
    purge(&pool).await;
}

#[tokio::test]
async fn observation_client_request_id_idempotency() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-OBSIDEM", None).await;
    let scenario = scn.id.to_string();
    let h = hub();
    let uri = "/service/scenario-operations/observations";
    let obs_rows = |key: String| {
        let pool = pool.clone();
        let scenario = scenario.clone();
        async move {
            let n: i64 = sqlx::query_scalar(
                r#"SELECT count(*) FROM isahl."zc_id_oper-observe_prj"
                    WHERE code LIKE 'C4D-OBS%' AND deleted_at IS NULL
                      AND meta->'c4d'->>'scenarioId' = $1
                      AND meta->'c4d'->>'clientRequestId' = $2"#,
            )
            .bind(&scenario)
            .bind(&key)
            .fetch_one(&pool)
            .await
            .unwrap();
            n
        }
    };

    let body = json!({"name": "幂等观测", "scenarioId": scenario, "clientRequestId": "k1"});
    let (st, first) = http(&pool, &h, Method::POST, uri, Some(body.clone())).await;
    assert_eq!(st, 201, "{first}");
    let first_id = first["id"].as_str().expect("string id").to_string();
    let (st, second) = http(&pool, &h, Method::POST, uri, Some(body.clone())).await;
    assert_eq!(st, 200, "{second}");
    assert_eq!(second["id"], first_id.as_str(), "重复请求返回既有行同 id");
    assert_eq!(obs_rows("k1".into()).await, 1, "幂等键只落一行观测");
    assert_eq!(
        event_count(
            &pool,
            "Alioth.scenario-operations.observation.created",
            &first_id
        )
        .await,
        1,
        "重复观测不重复事件"
    );

    // 不同 actor 同名 key 独立。
    let (st, other_actor) = http_as(&pool, &h, 2, Method::POST, uri, Some(body.clone())).await;
    assert_eq!(st, 201, "{other_actor}");
    assert_ne!(
        other_actor["id"].as_str().expect("string id"),
        first_id.as_str(),
        "不同操作者同名 key 独立创建"
    );
    assert_eq!(obs_rows("k1".into()).await, 2, "两个操作者各一行");

    // 空白 / 非法类型 400 且不落库。
    for (label, bad) in [
        (
            "空串",
            json!({"name": "x", "scenarioId": scenario, "clientRequestId": ""}),
        ),
        (
            "空白",
            json!({"name": "x", "scenarioId": scenario, "clientRequestId": "   "}),
        ),
        (
            "非字符串",
            json!({"name": "x", "scenarioId": scenario, "clientRequestId": 123}),
        ),
    ] {
        let (st, rejected) = http(&pool, &h, Method::POST, uri, Some(bad)).await;
        assert_eq!(st, 400, "{label}：{rejected}");
    }
    assert_eq!(obs_rows("".into()).await, 0, "空白 key 不得落库");

    // 未携带 key 保持原行为：每次创建新行。
    let plain = json!({"name": "无 key", "scenarioId": scenario});
    let (st1, a) = http(&pool, &h, Method::POST, uri, Some(plain.clone())).await;
    let (st2, b) = http(&pool, &h, Method::POST, uri, Some(plain)).await;
    assert_eq!((st1, st2), (201, 201));
    assert_ne!(a["id"], b["id"], "无 clientRequestId 每次新建");

    // 并发同 key 串行化为单行单事件。
    let conc = json!({"name": "并发观测", "scenarioId": scenario, "clientRequestId": "k-conc"});
    let ((st1, r1), (st2, r2)) = tokio::join!(
        http(&pool, &h, Method::POST, uri, Some(conc.clone())),
        http(&pool, &h, Method::POST, uri, Some(conc)),
    );
    let mut statuses = [st1, st2];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 201], "并发同 key 一创建一命中既有行");
    assert_eq!(r1["id"], r2["id"], "并发响应同 id");
    assert_eq!(obs_rows("k-conc".into()).await, 1, "并发只落一行");
    assert_eq!(
        event_count(
            &pool,
            "Alioth.scenario-operations.observation.created",
            r1["id"].as_str().unwrap()
        )
        .await,
        1,
        "并发只发一次事件"
    );

    // 无 DDL 载体：key 落在既有 JSONB 列。
    let stored_key: Option<String> = sqlx::query_scalar(
        r#"SELECT meta->'c4d'->>'clientRequestId' FROM isahl."zc_id_oper-observe_prj" WHERE id = $1"#,
    )
    .bind(first_id.parse::<i64>().unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_key.as_deref(), Some("k1"));

    sqlx::query(
        r#"DELETE FROM isahl."zc_id_oper-observe_prj" WHERE meta->'c4d'->>'scenarioId' = $1"#,
    )
    .bind(&scenario)
    .execute(&pool)
    .await
    .expect("清理观测夹具");
    purge(&pool).await;
}

#[tokio::test]
async fn mission_receipt_client_request_id_idempotency() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    let scn = create_scenario(&pool, "C4D-SCN-TEST-RCPTIDEM", None).await;
    let h = hub();
    let (st, mission) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/missions",
        Some(json!({
            "code": "C4D-MSN-TEST-RCPTIDEM",
            "notice": "幂等回执任务",
            "scenarioId": scn.id.to_string(),
        })),
    )
    .await;
    assert_eq!(st, 201, "{mission}");
    let mission_id = mission["id"].as_str().unwrap().to_string();
    let mid: i64 = mission_id.parse().unwrap();
    let collection = "/service/scenario-operations/mission-receipts";
    let legacy = format!("/service/scenario-operations/missions/{mission_id}/receipts");
    let scenario_str = scn.id.to_string();

    let count_receipts = |key: String, scenario: String| {
        let pool = pool.clone();
        async move {
            let n: i64 = sqlx::query_scalar(
                r#"SELECT count(*) FROM isahl."zc_id_even-log"
                    WHERE code = 'C4D-RCPT' AND deleted_at IS NULL
                      AND timeline->'c4d'->>'scenarioId' = $1
                      AND timeline->'c4d'->>'clientRequestId' = $2"#,
            )
            .bind(&scenario)
            .bind(&key)
            .fetch_one(&pool)
            .await
            .unwrap();
            n
        }
    };

    // 集合写径首次 201；重复集合写径与旧路径均 200 同 id，不追加行/桥/事件。
    let (st, first) = http(
        &pool,
        &h,
        Method::POST,
        collection,
        Some(json!({"missionId": mission_id, "receiptKind": "executed", "clientRequestId": "k2"})),
    )
    .await;
    assert_eq!(st, 201, "{first}");
    let first_id = first["id"].as_str().unwrap().to_string();
    let (st, dup) = http(
        &pool,
        &h,
        Method::POST,
        collection,
        Some(json!({"missionId": mission_id, "receiptKind": "executed", "clientRequestId": "k2"})),
    )
    .await;
    assert_eq!(st, 200, "{dup}");
    assert_eq!(dup["id"], first_id.as_str());
    let (st, dup_legacy) = http(
        &pool,
        &h,
        Method::POST,
        &legacy,
        Some(json!({"receiptKind": "executed", "clientRequestId": "k2"})),
    )
    .await;
    assert_eq!(st, 200, "{dup_legacy}");
    assert_eq!(dup_legacy["id"], first_id.as_str(), "两路由共享同一幂等域");
    assert_eq!(count_receipts("k2".into(), scenario_str.clone()).await, 1);
    let bridges: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_operation_rr_event" WHERE code = 'C4D-LNK' AND deleted_at IS NULL AND ref_left = $1"#,
    )
    .bind(mid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(bridges, 1, "重复回执不追加桥行");
    assert_eq!(
        event_count(
            &pool,
            "Alioth.scenario-operations.mission-receipt.created",
            &first_id
        )
        .await,
        1,
        "重复回执不重复事件"
    );

    // 空白 / 非法类型 400 不落库。
    let (st, rejected) = http(
        &pool,
        &h,
        Method::POST,
        collection,
        Some(json!({"missionId": mission_id, "receiptKind": "executed", "clientRequestId": "  "})),
    )
    .await;
    assert_eq!(st, 400, "集合空白：{rejected}");
    let st = http_status(
        &pool,
        &h,
        Method::POST,
        collection,
        Some(json!({"missionId": mission_id, "receiptKind": "executed", "clientRequestId": 9})),
    )
    .await;
    assert_eq!(st, 400, "集合非法类型 clientRequestId 必须 400");
    let (st, rejected) = http(
        &pool,
        &h,
        Method::POST,
        &legacy,
        Some(json!({"receiptKind": "executed", "clientRequestId": ""})),
    )
    .await;
    assert_eq!(st, 400, "旧路径空白 key：{rejected}");

    // 不同 actor 同 key 独立。
    let (st, other) = http_as(
        &pool,
        &h,
        2,
        Method::POST,
        collection,
        Some(json!({"missionId": mission_id, "receiptKind": "executed", "clientRequestId": "k2"})),
    )
    .await;
    assert_eq!(st, 201, "{other}");
    assert_ne!(other["id"].as_str().unwrap(), first_id.as_str());
    assert_eq!(count_receipts("k2".into(), scenario_str.clone()).await, 2);

    // 不同 kind（同 actor 同 key 观测）独立创建。
    let (st, obs) = http(
        &pool,
        &h,
        Method::POST,
        "/service/scenario-operations/observations",
        Some(json!({"name": "同 key 观测", "scenarioId": scenario_str, "clientRequestId": "k2"})),
    )
    .await;
    assert_eq!(st, 201, "{obs}");

    // 未携带 key 保持每次新建。
    let (st1, a) = http(
        &pool,
        &h,
        Method::POST,
        collection,
        Some(json!({"missionId": mission_id, "receiptKind": "acknowledged"})),
    )
    .await;
    let (st2, b) = http(
        &pool,
        &h,
        Method::POST,
        collection,
        Some(json!({"missionId": mission_id, "receiptKind": "acknowledged"})),
    )
    .await;
    assert_eq!((st1, st2), (201, 201), "{a} {b}");
    assert_ne!(a["id"], b["id"]);

    // 并发同 key 单行单事件。
    let conc =
        json!({"missionId": mission_id, "receiptKind": "executed", "clientRequestId": "k-conc-r"});
    let ((st1, r1), (st2, r2)) = tokio::join!(
        http(&pool, &h, Method::POST, collection, Some(conc.clone())),
        http(&pool, &h, Method::POST, collection, Some(conc)),
    );
    let mut statuses = [st1, st2];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 201], "并发同 key 串行化为单行");
    assert_eq!(r1["id"], r2["id"]);
    assert_eq!(
        count_receipts("k-conc-r".into(), scenario_str.clone()).await,
        1
    );
    assert_eq!(
        event_count(
            &pool,
            "Alioth.scenario-operations.mission-receipt.created",
            r1["id"].as_str().unwrap()
        )
        .await,
        1
    );

    // 无 DDL 载体：key 落 timeline.c4d.clientRequestId。
    let stored_key: Option<String> = sqlx::query_scalar(
        r#"SELECT timeline->'c4d'->>'clientRequestId' FROM isahl."zc_id_even-log" WHERE id = $1"#,
    )
    .bind(first_id.parse::<i64>().unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_key.as_deref(), Some("k2"));

    sqlx::query(
        r#"DELETE FROM isahl."zc_id_oper-observe_prj" WHERE meta->'c4d'->>'scenarioId' = $1"#,
    )
    .bind(&scenario_str)
    .execute(&pool)
    .await
    .ok();
    sqlx::query(
        r#"DELETE FROM isahl."zc_id_operation_rr_event" WHERE code = 'C4D-LNK' AND ref_left = $1"#,
    )
    .bind(mid)
    .execute(&pool)
    .await
    .ok();
    purge(&pool).await;
}

#[tokio::test]
async fn scenario_control_get_put_conflict_and_validation() {
    use actix_web::http::Method;
    let _guard = SERIAL.lock().await;
    let pool = connect_test_db().await;
    purge(&pool).await;
    // 控制快照全局唯一：测试基线清空 C4D-CTRL 行。
    sqlx::query(r#"DELETE FROM isahl."zc_id_even-log" WHERE code = 'C4D-CTRL'"#)
        .execute(&pool)
        .await
        .unwrap();

    let scn = create_scenario(&pool, "C4D-SCN-TEST-CTRL", None).await;
    let scn2 = create_scenario(&pool, "C4D-SCN-TEST-CTRL2", None).await;
    let target_repo = TargetRepository::from(pool.clone());
    let target = target_repo
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-CTRL".into()),
                name: Some("控制目标".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .unwrap();
    let target_other = target_repo
        .create(
            CreateTargetRequest {
                code: Some("C4D-TGT-TEST-CTRL-OTHER".into()),
                name: Some("别想定目标".into()),
                scenario_id: Some(scn2.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .unwrap();
    let mission_repo = MissionRepository::from(pool.clone());
    let mission = mission_repo
        .create(
            CreateMissionRequest {
                code: Some("C4D-MSN-TEST-CTRL".into()),
                notice: Some("控制任务".into()),
                scenario_id: Some(scn.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .unwrap();
    let mission_other = mission_repo
        .create(
            CreateMissionRequest {
                code: Some("C4D-MSN-TEST-CTRL-OTHER".into()),
                notice: Some("别想定任务".into()),
                scenario_id: Some(scn2.id.to_string()),
                ..Default::default()
            },
            USER,
        )
        .await
        .unwrap();
    let h = hub();
    let uri = "/service/scenario-operations/scenarios/control";
    let control_events = || {
        let pool = pool.clone();
        async move {
            let n: i64 = sqlx::query_scalar(
                r#"SELECT count(*) FROM isahl."zc_id_even-log"
                    WHERE code = 'C4D-DEV' AND deleted_at IS NULL
                      AND notice = 'Alioth.scenario-operations.scenario-control.updated'"#,
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            n
        }
    };
    let control_rows = || {
        let pool = pool.clone();
        async move {
            let (n, max_id): (i64, Option<i64>) = sqlx::query_as(
                r#"SELECT count(*), max(id) FROM isahl."zc_id_even-log"
                    WHERE code = 'C4D-CTRL' AND deleted_at IS NULL"#,
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            (n, max_id)
        }
    };

    // GET 初始 null。
    let (st, body) = http(&pool, &h, Method::GET, uri, None).await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["control"], serde_json::Value::Null);

    // 首次 PUT：append 一行 + 事件（scenarioId = S，entityId = 新行 id）。
    let base_events = control_events().await;
    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        uri,
        Some(json!({
            "activeScenarioId": scn.id.to_string(),
            "focus": {"kind": "target", "id": target.id.to_string()},
            "baseUpdatedAt": null,
        })),
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let control = body["control"].clone();
    assert_eq!(control["activeScenarioId"], scn.id.to_string());
    assert_eq!(control["focus"]["kind"], "target");
    assert_eq!(control["focus"]["id"], target.id.to_string());
    assert_eq!(control["updatedBy"], format!("user:{USER}"));
    let t1 = control["updatedAt"]
        .as_str()
        .expect("updatedAt")
        .to_string();

    let (st, got) = http(&pool, &h, Method::GET, uri, None).await;
    assert_eq!(st, 200, "{got}");
    assert_eq!(got["control"], control, "GET 返回同一快照");
    let (rows, max_id) = control_rows().await;
    assert_eq!(rows, 1);
    assert_eq!(control_events().await, base_events + 1);
    let (ev_scenario, ev_entity): (Option<String>, Option<String>) = sqlx::query_as(
        r#"SELECT timeline->'c4d'->>'scenarioId', timeline->'c4d'->>'entityId'
             FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-DEV' AND deleted_at IS NULL
              AND notice = 'Alioth.scenario-operations.scenario-control.updated'
            ORDER BY id DESC LIMIT 1"#,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ev_scenario.as_deref(), Some(scn.id.to_string().as_str()));
    assert_eq!(
        ev_entity,
        max_id.map(|id| id.to_string()),
        "事件 entityId = 新行 id"
    );
    let snapshot: serde_json::Value =
        sqlx::query_scalar(r#"SELECT timeline->'c4d' FROM isahl."zc_id_even-log" WHERE id = $1"#)
            .bind(max_id.unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(snapshot, control, "timeline.c4d 存服务端控制快照");

    // 覆盖需匹配 baseUpdatedAt：追加新行，旧行保留，焦点整份替换。
    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        uri,
        Some(json!({
            "activeScenarioId": scn2.id.to_string(),
            "focus": {"kind": "mission", "id": mission_other.id.to_string()},
            "baseUpdatedAt": t1,
        })),
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let t2 = body["control"]["updatedAt"].as_str().unwrap().to_string();
    assert_ne!(t2, t1, "服务端盖写新 updatedAt");
    assert_eq!(body["control"]["activeScenarioId"], scn2.id.to_string());
    assert_eq!(body["control"]["focus"]["kind"], "mission");
    assert_eq!(body["control"]["focus"]["id"], mission_other.id.to_string());
    let (rows, max_id2) = control_rows().await;
    assert_eq!(rows, 2, "append-only：旧行保留，新行追加");
    assert!(max_id2.unwrap() > max_id.unwrap());
    assert_eq!(control_events().await, base_events + 2);

    // 409：旧基准或当前有控制却传 null → 不落行、不发事件、GET 保持最新。
    for stale in [Some(t1.clone()), None] {
        let (st, rejected) = http(
            &pool,
            &h,
            Method::PUT,
            uri,
            Some(json!({
                "activeScenarioId": scn.id.to_string(),
                "focus": null,
                "baseUpdatedAt": stale,
            })),
        )
        .await;
        assert_eq!(st, 409, "基准不匹配：{rejected}");
    }
    assert_eq!(control_rows().await.0, 2);
    assert_eq!(control_events().await, base_events + 2);
    let (st, got) = http(&pool, &h, Method::GET, uri, None).await;
    assert_eq!(st, 200);
    assert_eq!(got["control"]["activeScenarioId"], scn2.id.to_string());

    // 400：非法 active / focus / 未知 kind / none 带 id / 跨想定焦点；均不追加行、不发事件。
    let invalid_bodies = [
        json!({"activeScenarioId": "999999999", "focus": null, "baseUpdatedAt": t2}),
        json!({"focus": null, "baseUpdatedAt": t2}),
        json!({"activeScenarioId": scn2.id.to_string(), "focus": {"kind": "target", "id": target.id.to_string()}, "baseUpdatedAt": t2}),
        json!({"activeScenarioId": scn.id.to_string(), "focus": {"kind": "target", "id": target_other.id.to_string()}, "baseUpdatedAt": t2}),
        json!({"activeScenarioId": scn2.id.to_string(), "focus": {"kind": "mission", "id": mission.id.to_string()}, "baseUpdatedAt": t2}),
        json!({"activeScenarioId": scn2.id.to_string(), "focus": {"kind": "none", "id": target.id.to_string()}, "baseUpdatedAt": t2}),
        json!({"activeScenarioId": scn2.id.to_string(), "focus": {"kind": "bogus", "id": null}, "baseUpdatedAt": t2}),
        json!({"activeScenarioId": scn2.id.to_string(), "focus": {"kind": "target"}, "baseUpdatedAt": t2}),
    ];
    for body in invalid_bodies {
        let (st, rejected) = http(&pool, &h, Method::PUT, uri, Some(body.clone())).await;
        assert_eq!(st, 400, "应拒绝 400：{body} → {rejected}");
    }
    assert_eq!(control_rows().await.0, 2, "被拒请求不得追加控制行");
    assert_eq!(
        control_events().await,
        base_events + 2,
        "被拒请求不得发事件"
    );

    // kind=none + id=null 归一；focus=null 清除。
    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        uri,
        Some(json!({
            "activeScenarioId": scn2.id.to_string(),
            "focus": {"kind": "none", "id": null},
            "baseUpdatedAt": t2,
        })),
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(
        body["control"]["focus"],
        json!({"kind": "none", "id": null})
    );
    let t3 = body["control"]["updatedAt"].as_str().unwrap().to_string();
    let (st, body) = http(
        &pool,
        &h,
        Method::PUT,
        uri,
        Some(json!({
            "activeScenarioId": scn.id.to_string(),
            "focus": null,
            "baseUpdatedAt": t3,
        })),
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["control"]["focus"], serde_json::Value::Null);
    assert_eq!(control_rows().await.0, 4);
    assert_eq!(control_events().await, base_events + 4);

    // 清理控制行与夹具。
    sqlx::query(r#"DELETE FROM isahl."zc_id_even-log" WHERE code = 'C4D-CTRL'"#)
        .execute(&pool)
        .await
        .unwrap();
    purge(&pool).await;
}
