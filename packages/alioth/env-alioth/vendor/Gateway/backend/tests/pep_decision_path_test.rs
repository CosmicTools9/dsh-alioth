//! Gateway PEP 判定路径测试——list/decide 的发起方式与**合并语义**。
//!
//! 覆盖（无 DB / 无 SSO 依赖：`NgacEnforcer::new_without_pool_with_pdp` 指向本地 stub PDP）：
//!   1. collection read 的 `list`、`decide` 与 `columns` 由一次 evaluation 承载；
//!   2. 两者均放行 → 200，且 `visible_ids` / 列授权注入为下游 header；
//!   3. `decide` 拒绝优先于 `list` 放行 → 403「Permission denied by policies」；
//!   4. `list` 拒绝优先于 `decide` 放行 → 403「List permission check failed or denied」
//!      （错误优先级与串行版逐字一致）；
//!   5. `decide` 不可用（PDP 5xx）→ fail-close 403「Policy decision service unavailable」。
//!   6. derived read 多类型（add-pep-derived-read-list-injection / fix-pep-derived-read-deny-empty-set）：
//!      单次聚合逐类型注入、`Some([])` 空集 `none` 头、`permitted=false` ⇒ 空集键非 403、
//!      list `Err` ⇒ 403、主类型 None 混合态 ⇒ 无头且锚键在 map、admin None 零键、
//!      普通 list / 数值 id / 无 enrich 回归面。

use actix_web::{
    http::StatusCode, test, web, App, HttpMessage, HttpRequest, HttpResponse, HttpServer,
};
use alioth_gateway::pep::NgacEnforcer;
use common::context::RequestContext;
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use ngac_contract::{PdpEvaluateRequest, PdpListRequest, ResourceRegistry, ResourceTypeDef};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 与 `NgacEnforcer::new_without_pool*` 内置公钥配对的测试私钥
/// （同 gateway_auth_tdd_test.rs / openapi_pep_integration_test.rs）。
const TEST_SSO_JWT_PRIVATE_KEY: &[u8] = b"-----BEGIN PRIVATE KEY-----\
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgD/UpJ7dxbI+3BhJs\
dDIxSFS+tdT9wSzVVS8z+Au6MRahRANCAATEcFhYPhVkFdIGNAiBwxQpu0cYRXc0\
roJB3RHF1LfIsaCxcnVep0snC4+8StUixIjfLAZ8Mc8+uqa43ndeNEFm\
-----END PRIVATE KEY-----";

/// 判定路径延迟：覆盖慢 PDP 下的请求编排。
const DECISION_LATENCY_MS: u64 = 150;

/// stub PDP 行为与观测。
struct StubPdp {
    decide_permitted: bool,
    decide_status: AtomicU16,
    list_permitted: bool,
    list_visible: Option<Vec<i64>>,
    /// 逐类型 list 行为覆盖（derived read 多类型用例）：未登记类型回落
    /// `list_permitted` / `list_visible`。
    list_by_type: Mutex<TypeVisibility>,
    /// 强制基础设施失败的类型（list 返回 500 ⇒ 客户端 Err ⇒ PEP 403）。
    list_error_types: Mutex<HashSet<String>>,
    /// list 决策命中的 resource_type 序列（多类型注入面观测，含重复）。
    list_types_hit: Mutex<Vec<String>>,
    columns_requests: Mutex<Vec<bool>>,
    malformed_lists: AtomicUsize,
    /// 畸形 params 注入开关（add-ngac-decision-params）：list 项携带非法 params
    /// 形态 ⇒ PDP 客户端反序列化失败 ⇒ PEP fail-close 403（判据面）
    malformed_params: AtomicUsize,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    hits: Mutex<Vec<String>>,
    /// evaluate 请求中的 decide 资源串（PEP 路径→资源映射观测面）。
    decide_resources: Mutex<Vec<String>>,
}

/// 逐类型 list 行为：resource_type → (permitted, visible_ids)。
type TypeVisibility = HashMap<String, (bool, Option<Vec<i64>>)>;

impl StubPdp {
    fn new(
        decide_permitted: bool,
        list_permitted: bool,
        list_visible: Option<Vec<i64>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            decide_permitted,
            decide_status: AtomicU16::new(200),
            list_permitted,
            list_visible,
            list_by_type: Mutex::new(HashMap::new()),
            list_error_types: Mutex::new(HashSet::new()),
            list_types_hit: Mutex::new(Vec::new()),
            columns_requests: Mutex::new(Vec::new()),
            malformed_lists: AtomicUsize::new(0),
            malformed_params: AtomicUsize::new(0),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            hits: Mutex::new(Vec::new()),
            decide_resources: Mutex::new(Vec::new()),
        })
    }

    fn hits(&self) -> Vec<String> {
        self.hits.lock().expect("stub hits lock").clone()
    }

    fn list_types_hit(&self) -> Vec<String> {
        self.list_types_hit
            .lock()
            .expect("stub list types lock")
            .clone()
    }

    fn decide_resources(&self) -> Vec<String> {
        self.decide_resources
            .lock()
            .expect("stub decide resources lock")
            .clone()
    }

    /// 登记逐类型 list 行为（内部可变，无需 mut 绑定）。
    fn with_type_visibility(
        self: &Arc<Self>,
        resource_type: &str,
        permitted: bool,
        visible: Option<Vec<i64>>,
    ) {
        self.list_by_type
            .lock()
            .expect("stub list_by_type lock")
            .insert(resource_type.to_string(), (permitted, visible));
    }

    /// 登记基础设施失败类型（聚合响应携带逐项错误）。
    fn with_type_error(self: &Arc<Self>, resource_type: &str) {
        self.list_error_types
            .lock()
            .expect("stub list_error_types lock")
            .insert(resource_type.to_string());
    }
}

/// 记录命中 + 并发峰值，并占用一段判定时延。
async fn observe(state: &Arc<StubPdp>, endpoint: &str) {
    state
        .hits
        .lock()
        .expect("stub hits lock")
        .push(endpoint.to_string());
    let in_flight = state.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    state.max_in_flight.fetch_max(in_flight, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(DECISION_LATENCY_MS)).await;
    state.in_flight.fetch_sub(1, Ordering::SeqCst);
}

async fn decide_handler(state: web::Data<Arc<StubPdp>>) -> HttpResponse {
    observe(&state, "decide").await;
    let status = state.decide_status.load(Ordering::SeqCst);
    if status != 200 {
        return HttpResponse::build(StatusCode::from_u16(status).expect("valid stub status"))
            .finish();
    }
    HttpResponse::Ok().json(json!({ "permitted": state.decide_permitted, "reason": "stub" }))
}

async fn list_handler(
    state: web::Data<Arc<StubPdp>>,
    req: web::Json<PdpListRequest>,
) -> HttpResponse {
    observe(&state, "list").await;
    state
        .list_types_hit
        .lock()
        .expect("stub list types lock")
        .push(req.resource_type.clone());
    if state
        .list_error_types
        .lock()
        .expect("stub list_error_types lock")
        .contains(&req.resource_type)
    {
        return HttpResponse::InternalServerError().finish();
    }
    let (permitted, visible) = state
        .list_by_type
        .lock()
        .expect("stub list_by_type lock")
        .get(&req.resource_type)
        .cloned()
        .unwrap_or((state.list_permitted, state.list_visible.clone()));
    HttpResponse::Ok().json(json!({
        "permitted": permitted,
        "reason": "stub",
        "visible_ids": visible,
    }))
}

async fn columns_handler(state: web::Data<Arc<StubPdp>>) -> HttpResponse {
    observe(&state, "columns").await;
    HttpResponse::Ok().json(json!({
        "permitted": true,
        "reason": "stub",
        "columns": ["*"],
    }))
}

async fn evaluate_handler(
    state: web::Data<Arc<StubPdp>>,
    req: web::Json<PdpEvaluateRequest>,
) -> HttpResponse {
    observe(&state, "evaluate").await;
    state
        .decide_resources
        .lock()
        .expect("stub decide resources lock")
        .push(req.decision.resource.clone());
    if state.decide_status.load(Ordering::SeqCst) != 200 {
        return HttpResponse::InternalServerError().finish();
    }
    state
        .columns_requests
        .lock()
        .expect("stub columns requests lock")
        .push(req.columns);
    let mut lists = Vec::new();
    let mut list_errors = Vec::new();
    for resource_type in &req.list_types {
        state
            .list_types_hit
            .lock()
            .expect("stub list types lock")
            .push(resource_type.clone());
        if state
            .list_error_types
            .lock()
            .expect("stub list errors lock")
            .contains(resource_type)
        {
            lists.push(json!({"permitted": false, "reason": "stub", "visible_ids": null}));
            list_errors.push(json!("stub list failure"));
            continue;
        }
        let (permitted, visible) = state
            .list_by_type
            .lock()
            .expect("stub list visibility lock")
            .get(resource_type)
            .cloned()
            .unwrap_or((state.list_permitted, state.list_visible.clone()));
        let mut item = json!({"permitted": permitted, "reason": "stub", "visible_ids": visible});
        if state.malformed_params.load(Ordering::SeqCst) != 0 {
            item["params"] = json!("not-an-object");
        }
        lists.push(item);
        list_errors.push(Value::Null);
    }
    if state.malformed_lists.load(Ordering::SeqCst) != 0 {
        lists.clear();
        list_errors.clear();
    }
    HttpResponse::Ok().json(json!({
        "decision": {"permitted": state.decide_permitted, "reason": "stub"},
        "lists": lists,
        "list_errors": list_errors,
        "columns": req.columns.then(|| json!({
            "permitted": true, "reason": "stub", "columns": ["*"]
        }))
    }))
}

/// 启动 stub PDP（独立线程 + 独立 actix System），返回 base url。
fn spawn_stub_pdp(state: Arc<StubPdp>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("stub local addr").to_string();
    drop(listener);

    let bind_addr = addr.clone();
    std::thread::spawn(move || {
        let system = actix_web::rt::System::new();
        system.block_on(async move {
            let _ = HttpServer::new(move || {
                App::new()
                    .app_data(web::Data::new(state.clone()))
                    .route("/api/ngac/pdp/decide", web::post().to(decide_handler))
                    .route("/api/ngac/pdp/list", web::post().to(list_handler))
                    .route("/api/ngac/pdp/columns", web::post().to(columns_handler))
                    .route("/api/ngac/pdp/evaluate", web::post().to(evaluate_handler))
            })
            .workers(1)
            .bind(&bind_addr)
            .expect("bind stub pdp")
            .run()
            .await;
        });
    });

    // 就绪探活（避免首请求竞态）
    for _ in 0..100 {
        if std::net::TcpStream::connect(&addr).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    format!("http://{addr}")
}

/// 签发测试 JWT（ES256，自然人主体、无 sid → 跳过会话吊销校验）。
fn issue_token(sub: &str) -> String {
    let now = chrono::Utc::now().timestamp() as usize;
    let claims = json!({
        "sub": sub,
        "exp": now + 3600,
        "iat": now,
        "email": "tester@alioth.test",
        "username": "tester",
        "sid": "",
        "iss": "http://localhost:9002",
        "aud": "http://localhost:9002",
        "scope": "",
        "svc_user_id": 0,
    });
    encode(
        &Header::new(Algorithm::ES256),
        &claims,
        &EncodingKey::from_ec_pem(TEST_SSO_JWT_PRIVATE_KEY).expect("test ec key"),
    )
    .expect("sign test token")
}

/// 回显 PEP 注入的授权 header，供断言注入结果。
async fn echo_auth_headers(req: HttpRequest) -> HttpResponse {
    let header = |name: &str| {
        req.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    HttpResponse::Ok().json(json!({
        "visible_ids": header("x-visible-ids"),
        "authorized_columns": header("x-authorized-columns"),
    }))
}

/// 回显 PEP 注入的 `RequestContext.visible_resource_ids` 多类型 map（BTreeMap 键序稳定）
/// 与 `x-visible-ids` 头，供 derived read 注入面断言。
async fn echo_visible_map(req: HttpRequest) -> HttpResponse {
    let map: BTreeMap<String, Vec<i64>> = req
        .extensions()
        .get::<RequestContext>()
        .map(|ctx| {
            ctx.visible_resource_ids
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default();
    let header = req
        .headers()
        .get("x-visible-ids")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    HttpResponse::Ok().json(json!({ "visible_map": map, "visible_ids": header }))
}

/// 回显 PEP 注入的交付形态标记（access-control `standalone-mode-explicit-strict-helper`）。
async fn echo_standalone(req: HttpRequest) -> HttpResponse {
    let standalone = req
        .extensions()
        .get::<RequestContext>()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false);
    HttpResponse::Ok().json(json!({ "ngac_standalone": standalone }))
}

/// CTA 注册表（镜像 ns 组合根 `gateway-host::resource_registry` 的 CTA 声明面——
/// 平台测试内只允许测试构造，生产面归 ns 仓）。
fn cta_registry() -> ResourceRegistry {
    let mut reg = ResourceRegistry::new();
    reg.register_all(vec![
        ResourceTypeDef::new("exchange_events", "zc_id_event")
            .with_derived_enrich(&["exchange_places"]),
        ResourceTypeDef::new("exchange_places", "zc_id_place"),
        ResourceTypeDef::new("causal_links", "zc_id_event_rr_reason")
            .with_derived_enrich(&["exchange_events", "exchange_places"]),
        // 子资源读形态（`/{collection}/{id}/{suffix}`）：精度端点的聚合输入是
        // `zc_id_event`（exchange_events）⇒ 只声明锚，主类型归 decide
        // （change add-pep-id-suffix-enrich-injection）。
        ResourceTypeDef::new("forecast_scenarios", "zc_id_plan")
            .with_derived_enrich(&["exchange_events"]),
        ResourceTypeDef::new("forecast_accuracy", "zc_id_leve-standard"),
    ]);
    reg
}

/// 指定注册表的 enforcer 测试形态（判定路径验证不依赖真实 SSO/DB）。
fn enforcer_with(registry: ResourceRegistry, pdp_url: String) -> NgacEnforcer {
    NgacEnforcer::new_without_pool_with_pdp(pdp_url).with_resource_registry(registry)
}

#[tokio::test]
async fn forged_inbound_rls_headers_are_stripped_before_injection() {
    // seam 测试（MC / NGAC_SPEC §5.5.4「入站剥离」）：客户端伪造的
    // X-Visible-Ids / X-Authorized-Columns MUST 被 PEP 无条件剥离——
    // 下游 header 只可能来自受信通道注入（fail-closed 铁律的回归锁）。
    let stub = StubPdp::new(true, true, Some(vec![7]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(NgacEnforcer::new_without_pool_with_pdp(spawn_stub_pdp(
                    Arc::clone(&stub),
                )))
                .route("/engineers", web::get().to(echo_auth_headers)),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/engineers")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        // 伪造：越权 id 集 + 全量列
        .insert_header(("X-Visible-Ids", "999,888"))
        .insert_header(("X-Authorized-Columns", "*"))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["visible_ids"], "7",
        "伪造入站 X-Visible-Ids 被剥离，仅受信注入值可见"
    );
    assert_eq!(
        body["authorized_columns"], "*",
        "PDP 全量列授权（stub columns=*）覆盖伪造值——注入面只有受信通道"
    );
}

#[tokio::test]
async fn collection_read_uses_single_evaluation_and_injects_visible_ids() {
    let stub = StubPdp::new(true, true, Some(vec![7, 8]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(NgacEnforcer::new_without_pool_with_pdp(spawn_stub_pdp(
                    Arc::clone(&stub),
                )))
                .route("/engineers", web::get().to(echo_auth_headers)),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/engineers")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["visible_ids"], "7,8",
        "visible_ids 应注入 X-Visible-Ids"
    );
    assert_eq!(body["authorized_columns"], "*", "read 动作应注入列授权");

    assert_eq!(
        stub.hits(),
        vec!["evaluate"],
        "decide/list/columns 必须合并为一次 evaluation"
    );
}

#[tokio::test]
async fn unavailable_probe_bypasses_column_cache_without_caching_decision() {
    let stub = StubPdp::new(true, true, Some(vec![7]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(NgacEnforcer::new_without_pool_with_pdp(spawn_stub_pdp(
                    Arc::clone(&stub),
                )))
                .route("/engineers", web::get().to(echo_auth_headers)),
        ),
    )
    .await;
    for _ in 0..2 {
        let req = test::TestRequest::get()
            .uri("/api/engineers")
            .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
            .to_request();
        assert_eq!(test::call_service(&app, req).await.status(), 200);
    }
    assert_eq!(stub.hits(), vec!["evaluate", "evaluate"]);
    assert_eq!(
        stub.columns_requests
            .lock()
            .expect("columns requests")
            .clone(),
        vec![true, true],
        "探针不可用时不服务陈旧列缓存，decide/list 仍实时 evaluation"
    );
}

#[tokio::test]
async fn decide_deny_wins_over_permitted_list() {
    let stub = StubPdp::new(false, true, Some(vec![7, 8]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(NgacEnforcer::new_without_pool_with_pdp(spawn_stub_pdp(
                    Arc::clone(&stub),
                )))
                .route("/engineers", web::get().to(echo_auth_headers)),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/engineers")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 403);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["reason"], "Permission denied by policies");
}

#[tokio::test]
async fn incomplete_evaluation_lists_fail_closed() {
    let stub = StubPdp::new(true, true, Some(vec![7]));
    stub.malformed_lists.store(1, Ordering::SeqCst);
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(NgacEnforcer::new_without_pool_with_pdp(spawn_stub_pdp(
                    Arc::clone(&stub),
                )))
                .route("/engineers", web::get().to(echo_auth_headers)),
        ),
    )
    .await;
    let req = test::TestRequest::get()
        .uri("/api/engineers")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), 403);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["reason"], "Policy decision service unavailable");
}

#[tokio::test]
async fn list_denial_takes_priority_over_permitted_decide() {
    let stub = StubPdp::new(true, false, None);
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(NgacEnforcer::new_without_pool_with_pdp(spawn_stub_pdp(
                    Arc::clone(&stub),
                )))
                .route("/engineers", web::get().to(echo_auth_headers)),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/engineers")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 403);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["reason"], "List permission check failed or denied",
        "list 失败/拒绝优先返回其 403（错误优先级与串行版一致）"
    );
}

#[tokio::test]
async fn decide_unavailable_fails_closed() {
    let stub = StubPdp::new(true, true, Some(vec![1]));
    stub.decide_status.store(500, Ordering::SeqCst);
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(NgacEnforcer::new_without_pool_with_pdp(spawn_stub_pdp(
                    Arc::clone(&stub),
                )))
                .route("/engineers", web::get().to(echo_auth_headers)),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/engineers")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 403);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["reason"], "Policy decision service unavailable");
}

// ── derived read 多类型注入（add-pep-derived-read-list-injection）──

#[tokio::test]
async fn derived_read_injects_all_declared_types() {
    // derived read（/{collection}/{suffix}）按注册表清单并发发起逐类型 list；
    // visible_ids 逐类型写 map；x-visible-ids 保持主类型单值语义。
    let stub = StubPdp::new(true, true, None);
    stub.with_type_visibility("exchange_events", true, Some(vec![1, 2]));
    stub.with_type_visibility("exchange_places", true, Some(vec![3]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/exchange-spacetime/exchange-events/timeline",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/exchange-spacetime/exchange-events/timeline")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["visible_map"]["exchange_events"],
        json!([1, 2]),
        "主类型可见集写入 map"
    );
    assert_eq!(
        body["visible_map"]["exchange_places"],
        json!([3]),
        "enrich 锚类型可见集写入 map"
    );
    assert_eq!(
        body["visible_ids"], "1,2",
        "x-visible-ids 头保持主类型单值语义"
    );

    let mut types = stub.list_types_hit();
    types.sort();
    assert_eq!(
        types,
        vec!["exchange_events", "exchange_places"],
        "主类型 + enrich 锚各发一次 list"
    );
    assert_eq!(
        stub.hits(),
        vec!["evaluate"],
        "decide + 2×list 必须位于同一次 evaluation"
    );
}

#[tokio::test]
async fn derived_read_empty_set_yields_none_header_and_empty_map_entries() {
    // NGAC_SPEC §6.2：Some([]) = 显式空授权 → 空集键 + `none` 头（非 403），
    // ns 侧据此返回空集合 DTO（非全量）。
    let stub = StubPdp::new(true, true, None);
    stub.with_type_visibility("exchange_events", true, Some(vec![]));
    stub.with_type_visibility("exchange_places", true, Some(vec![]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/exchange-spacetime/exchange-events/timeline",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/exchange-spacetime/exchange-events/timeline")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200, "空授权 = 空集合 DTO，不是 403");
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["visible_ids"], "none", "空集注入显式 none 标记");
    assert_eq!(
        body["visible_map"]["exchange_events"],
        json!([]),
        "空集键必须存在（键缺失 = Unrestricted）"
    );
    assert_eq!(body["visible_map"]["exchange_places"], json!([]));
}

#[tokio::test]
async fn derived_read_type_denied_maps_to_empty_set() {
    // PDP list permitted=false（主体对该类型零可见行）⇒ 该类型写空集键
    // （行级 fail-close 零行，下游空集合 DTO 非 403；Q9 响应形状稳定），
    // 其余类型照常注入；403 仅由 decide / 基础设施失败承担。
    let stub = StubPdp::new(true, true, None);
    stub.with_type_visibility("exchange_events", true, Some(vec![1]));
    stub.with_type_visibility("exchange_places", false, None);
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/exchange-spacetime/exchange-events/timeline",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/exchange-spacetime/exchange-events/timeline")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200, "PDP 明确拒绝 = 空集降级，非 403");
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["visible_map"]["exchange_events"], json!([1]));
    assert_eq!(
        body["visible_map"]["exchange_places"],
        json!([]),
        "拒绝类型写空集键（Empty 恒零行）"
    );
    assert_eq!(body["visible_ids"], "1", "头仍只镜像主类型显式集");
}

#[tokio::test]
async fn derived_read_primary_none_writes_anchor_keys_without_header() {
    // 混合态：主类型 visible_ids=None（bootstrap/admin）+ 锚 Some ⇒ 锚键写 map、
    // 头不注入（头 MUST 只镜像主类型，锚集合不得冒充）。
    let stub = StubPdp::new(true, true, None);
    stub.with_type_visibility("exchange_events", true, None);
    stub.with_type_visibility("exchange_places", true, Some(vec![3]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/exchange-spacetime/exchange-events/timeline",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/exchange-spacetime/exchange-events/timeline")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["visible_map"],
        json!({ "exchange_places": [3] }),
        "主类型 None 不写键，锚类型照常写键"
    );
    assert_eq!(
        body["visible_ids"], "",
        "主类型 None ⇒ 无头（锚集合不得写入头）"
    );
}

#[tokio::test]
async fn derived_read_list_infra_failure_fails_closed() {
    // list 基础设施失败（PDP 5xx ⇒ Err）⇒ 403 fail-close（与 decide 不可用同语义；
    // 错误消息与既有 list 失败路径逐字一致）。
    let stub = StubPdp::new(true, true, None);
    stub.with_type_visibility("exchange_events", true, Some(vec![1]));
    stub.with_type_error("exchange_places");
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/exchange-spacetime/exchange-events/timeline",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/exchange-spacetime/exchange-events/timeline")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 403);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["reason"], "List permission check failed or denied");
}

#[tokio::test]
async fn derived_read_admin_none_leaves_no_keys_and_header() {
    // visible_ids=None（admin/无约束）→ 不写任何键、不注入 header（全量，向后兼容）。
    let stub = StubPdp::new(true, true, None);
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/causal-analysis/causal-links/graph",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/causal-analysis/causal-links/graph")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["visible_map"], json!({}), "admin None 不写任何 map 键");
    assert_eq!(body["visible_ids"], "", "admin None 不注入 x-visible-ids");

    let mut types = stub.list_types_hit();
    types.sort();
    assert_eq!(
        types,
        vec!["causal_links", "exchange_events", "exchange_places"],
        "admin 仍对全部类型发起 list 决策"
    );
}

#[tokio::test]
async fn plain_collection_list_stays_single_type() {
    // 无 suffix 段 = collection read：仅主类型 list，不追加 enrich（无额外 PDP 调用）。
    let stub = StubPdp::new(true, true, Some(vec![9]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/causal-analysis/causal-links",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/causal-analysis/causal-links")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["visible_map"],
        json!({ "causal_links": [9] }),
        "普通 list 只注主类型"
    );
    assert_eq!(stub.list_types_hit(), vec!["causal_links"]);
}

#[tokio::test]
async fn numeric_id_stays_single_point_decision() {
    // 数值 {id} = 单点决策：无 list 调用、无 map 注入（现状不变）。
    let stub = StubPdp::new(true, true, Some(vec![9]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/causal-analysis/causal-links/123",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/causal-analysis/causal-links/123")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["visible_map"], json!({}));
    assert_eq!(
        stub.list_types_hit(),
        Vec::<String>::new(),
        "单点决策无 list"
    );
}

#[tokio::test]
async fn registered_entity_without_enrich_stays_single_type() {
    // 已注册但未声明 enrich 的实体：derived read 仅发主类型 list（= 改动前行为逐字，
    // 平台默认集 / 其他 ns 注册表零回归）。
    let stub = StubPdp::new(true, true, Some(vec![5]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/exchange-spacetime/exchange-places/stats",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/exchange-spacetime/exchange-places/stats")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["visible_map"], json!({ "exchange_places": [5] }));
    assert_eq!(stub.list_types_hit(), vec!["exchange_places"]);
}

#[tokio::test]
async fn id_with_suffix_injects_anchors_only() {
    // 子资源读 `/{collection}/{id}/{suffix}`（change add-pep-id-suffix-enrich-injection）：
    // 主类型行级访问由 decide 覆盖 ⇒ 只发锚 list；锚可见集写 map；头不注入（无主类型 list）。
    let stub = StubPdp::new(true, true, Some(vec![123]));
    stub.with_type_visibility("exchange_events", true, Some(vec![7, 8]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/future-forecast/forecast-scenarios/123/accuracy",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/future-forecast/forecast-scenarios/123/accuracy")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["visible_map"],
        json!({ "exchange_events": [7, 8] }),
        "只有锚类型入 map（主类型由 decide 覆盖）"
    );
    assert_eq!(
        body["visible_ids"], "",
        "子资源读形态不注入 x-visible-ids（锚集合 MUST NOT 冒充主类型）"
    );
    assert_eq!(
        stub.list_types_hit(),
        vec!["exchange_events"],
        "仅锚类型一次 list（主类型零 list）"
    );
}

#[tokio::test]
async fn id_with_suffix_anchor_denied_maps_to_empty_set() {
    // 锚类型 PDP 明确拒绝 ⇒ 空集键 + 200（聚合输入为空，非拒绝——与 derived read 同口径）。
    let stub = StubPdp::new(true, true, Some(vec![123]));
    stub.with_type_visibility("exchange_events", false, None);
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/future-forecast/forecast-scenarios/123/accuracy",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/future-forecast/forecast-scenarios/123/accuracy")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200, "锚拒绝 = 空聚合，非 403");
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["visible_map"], json!({ "exchange_events": [] }));
    assert_eq!(body["visible_ids"], "");
}

#[tokio::test]
async fn id_with_suffix_without_enrich_has_no_list() {
    // 未声明 enrich 锚的实体：子资源读形态零 list（与数值 {id} 逐字一致）。
    let stub = StubPdp::new(true, true, Some(vec![9]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route(
                    "/service/exchange-spacetime/exchange-places/9/stats",
                    web::get().to(echo_visible_map),
                ),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/service/exchange-spacetime/exchange-places/9/stats")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["visible_map"], json!({}));
    assert_eq!(stub.list_types_hit(), Vec::<String>::new());
}

#[tokio::test]
async fn standalone_branch_marks_request_context() {
    // 无 PDP 客户端（`new_without_pool`）⇒ PEP 走 standalone 分支：持有效 JWT 放行，
    // 且 RequestContext 显式标记 `ngac_standalone=true`（下游命令据此走严格 helper，
    // 不再以 schema 探针猜交付形态）。
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(NgacEnforcer::new_without_pool())
                .route("/engineers", web::get().to(echo_standalone)),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/engineers")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200, "standalone 形态持有效 JWT 即放行");
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["ngac_standalone"],
        json!(true),
        "无 PDP 分支 MUST 显式标记 standalone"
    );
}

#[tokio::test]
async fn remote_branch_leaves_context_not_standalone() {
    // 有 PDP 客户端（remote 形态）⇒ 标记保持 false：远端故障必须 fail-close，
    // 不得被误当作 standalone 放行。
    let stub = StubPdp::new(true, true, Some(vec![7]));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(
                    cta_registry(),
                    spawn_stub_pdp(Arc::clone(&stub)),
                ))
                .route("/engineers", web::get().to(echo_standalone)),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/engineers")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;

    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["ngac_standalone"],
        json!(false),
        "remote 分支 MUST NOT 标记 standalone"
    );
}

// ── 判决参数装配（add-ngac-decision-params）────────────────────────────

/// 回显 PEP 装配的 `RequestContext.decision_params`（None ⇒ `params: null`）。
async fn echo_decision_params(req: HttpRequest) -> HttpResponse {
    let params = req
        .extensions()
        .get::<RequestContext>()
        .and_then(|ctx| ctx.decision_params.clone());
    HttpResponse::Ok().json(json!({ "params": params }))
}

#[tokio::test]
async fn pinned_row_filters_are_assembled_into_request_context() {
    let stub = StubPdp::new(true, true, Some(vec![7]));
    let mut reg = ResourceRegistry::new();
    // ns 组合根钉死参数声明面（fixed-params）：租户过滤条件合取
    reg.register(
        ResourceTypeDef::new("engineers", "zc_id_identity").with_pinned_filter(
            ngac_decision::params::RowScopeConjunct::Condition {
                field: "tenant_id".into(),
                op: ngac_decision::params::ConditionOp::Eq,
                value: json!(5),
            },
        ),
    );
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(reg, spawn_stub_pdp(Arc::clone(&stub))))
                .route("/engineers", web::get().to(echo_decision_params)),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/engineers")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    let row_scope = body["params"]["row_scope"]
        .as_array()
        .expect("params.row_scope 应装配");
    assert_eq!(row_scope.len(), 1, "钉死合取经合并语义单源进入上下文");
    assert_eq!(row_scope[0]["kind"], "condition");
    assert_eq!(row_scope[0]["field"], "tenant_id");
    assert_eq!(row_scope[0]["op"], "eq");
    assert_eq!(row_scope[0]["value"], json!(5));
}

#[tokio::test]
async fn registry_without_pins_yields_no_params() {
    let stub = StubPdp::new(true, true, Some(vec![7]));
    let mut reg = ResourceRegistry::new();
    reg.register(ResourceTypeDef::new("engineers", "zc_id_identity"));
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(reg, spawn_stub_pdp(Arc::clone(&stub))))
                .route("/engineers", web::get().to(echo_decision_params)),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/engineers")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), 200);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["params"],
        json!(null),
        "空合取 ⇒ params 不进上下文（既有语义逐字不变）"
    );
}

// ── PDP params 载荷 fail-closed（add-ngac-decision-params）──────────────

#[tokio::test]
async fn malformed_pdp_params_fail_closed() {
    // PDP list 响应携带畸形 params（非对象形态）⇒ 客户端反序列化失败 ⇒
    // PEP 走基础设施失败路径 403（fail-close；MUST NOT 静默忽略未知载荷）
    let stub = StubPdp::new(true, true, Some(vec![7]));
    stub.malformed_params.store(1, Ordering::SeqCst);
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(NgacEnforcer::new_without_pool_with_pdp(spawn_stub_pdp(
                    Arc::clone(&stub),
                )))
                .route("/engineers", web::get().to(echo_auth_headers)),
        ),
    )
    .await;

    let req = test::TestRequest::get()
        .uri("/api/engineers")
        .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "畸形 params = PDP 响应不可解析 ⇒ fail-close 403"
    );
}

// ── PEP 路径→资源映射（ngac-decision-chain：唯一实现 = resolve_path）────────

#[tokio::test]
async fn pep_resolution_uses_resolve_path_prefix_rule_longest_and_fallback() {
    // PEP 路径→资源单源 = ResourceRegistry::resolve_path：
    // 前缀规则优先（最长前缀胜出），未命中回退 resolve() 实体解析。
    let stub = StubPdp::new(true, true, None);
    let registry = ResourceRegistry::new()
        .with_alioth_defaults()
        .with_prefix_rule("/api/service/consolidation/", "consolidation_reports", -1)
        .with_prefix_rule(
            "/api/service/consolidation/reports",
            "consolidation_report_detail",
            -2,
        );
    let app = test::init_service(
        App::new().service(
            web::scope("/api")
                .wrap(enforcer_with(registry, spawn_stub_pdp(Arc::clone(&stub))))
                .route(
                    "/service/consolidation/reports/42",
                    web::get().to(echo_auth_headers),
                )
                .route(
                    "/service/consolidation/balances",
                    web::get().to(echo_auth_headers),
                )
                .route(
                    "/service/identity/engineers",
                    web::get().to(echo_auth_headers),
                ),
        ),
    )
    .await;

    for path in [
        "/api/service/consolidation/reports/42",
        "/api/service/consolidation/balances",
        "/api/service/identity/engineers",
    ] {
        let req = test::TestRequest::get()
            .uri(path)
            .insert_header(("Authorization", format!("Bearer {}", issue_token("42"))))
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(resp.status(), 200, "path={path}");
    }

    assert_eq!(
        stub.decide_resources(),
        vec![
            "consolidation_report_detail:-2",
            "consolidation_reports:-1",
            "engineers:0",
        ],
        "前缀规则最长优先；未命中回退 resolve() 实体解析"
    );
}
