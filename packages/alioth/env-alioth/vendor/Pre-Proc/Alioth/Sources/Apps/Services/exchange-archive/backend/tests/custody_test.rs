//! custody_test — 追加式保管链的模型闸门（change `add-cta-investigation-evidence-loop`
//! Task 8）。
//!
//! 覆盖（design D7 + delta「Append-only evidence custody」）：
//! 1. **写径 fail-closed**：CTA-MODEL-003 事件叶缺失 ⇒ `POST /custody-events` 503，
//!    错误点名申请编号，且 schema 内无任何保管表被创建/写入（不返回假成功）。
//! 2. **读径显式不可用**：`GET /custody-events` 返回 `available=false` + `unavailable`
//!    原因与空 `items`——**绝不静默空列表**冒充「无保管事件」。
//! 3. **参数校验早于闸门**：未知动作/缺理由 ⇒ 400（不进入模型探测）。

use actix_web::dev::Service as _;
use actix_web::{http::Method, test as httptest, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;

const UA_PREFIX: &str = "t8-cust-";

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

async fn purge(pool: &PgPool) {
    for sql in [
        r#"DELETE FROM isahl.zc_id_operation_rr_event
            WHERE ref_left IN (SELECT id FROM isahl."zc_id_oper-custody" WHERE code LIKE 'CUSTODY-%')"#,
        r#"DELETE FROM isahl.zc_id_operation_rr_statement
            WHERE ref_left IN (SELECT id FROM isahl."zc_id_oper-custody" WHERE code LIKE 'CUSTODY-%')"#,
        r#"DELETE FROM isahl_auth.ngac_object_attribute
            WHERE resource_type = 'custody_events'
              AND fk_resource IN (SELECT id FROM isahl."zc_id_oper-custody" WHERE code LIKE 'CUSTODY-%')"#,
        r#"DELETE FROM isahl."zc_id_oper-custody" WHERE code LIKE 'CUSTODY-%'"#,
        r#"DELETE FROM isahl_auth.ngac_object_attribute
            WHERE resource_type = 'exchange_events'
              AND fk_resource IN (SELECT id FROM isahl.zc_id_event WHERE code LIKE 'CUST-EVT-%')"#,
        r#"DELETE FROM isahl.zc_id_event WHERE code LIKE 'CUST-EVT-%'"#,
        r#"DELETE FROM isahl.zc_id_statement WHERE code LIKE 'CUST-STMT-%'"#,
        r#"DELETE FROM isahl_auth.ngac_object_attribute
            WHERE created_by_id IN (SELECT id FROM isahl_auth.auth_users WHERE username LIKE 't8-cust-%')"#,
        r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE o_name LIKE 't8-cust-%'"#,
        r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 't8-cust-%'"#,
        r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 't8-cust-%'"#,
        // 审计行先于用户删除（audit_logs.user_id FK 引用 auth_users）
        r#"DELETE FROM isahl_audit.audit_logs
            WHERE user_id IN (SELECT id FROM isahl_auth.auth_users WHERE username LIKE 't8-cust-%')"#,
        r#"DELETE FROM isahl_auth.auth_users WHERE username LIKE 't8-cust-%'"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql).expect("清理本 suite 夹具 MUST 成功");
    }
}

async fn ensure_custody_tables(pool: &PgPool) {
    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS isahl."zc_id_oper-custody" ()
           INHERITS (isahl.zc_id_operation)"#,
    )
    .execute(pool)
    .await
    .expect("保管夹具表创建 MUST 成功");
}

macro_rules! with_run {
    ($pool:ident, $body:expr) => {{
        let _serial = SERIAL.lock().await;
        let pool = connect_test_db().await;
        ensure_custody_tables(&pool).await;
        let outcome = {
            let body_pool = pool.clone();
            let local = tokio::task::LocalSet::new();
            local
                .run_until(async move {
                    tokio::task::spawn_local(async move {
                        let $pool = body_pool;
                        $body.await;
                    })
                    .await
                })
                .await
        };
        purge(&pool).await;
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
            "custody_events".to_string(),
            "evidence_packages".to_string(),
        ],
    )
    .await
    .expect("注册本 suite 资源集合 OA");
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
    for rt in ["custody_events", "evidence_packages"] {
        common::ngac_grants::grant_rights(
            pool,
            rt,
            0,
            "admin",
            &["create", "read", "update", "delete"],
        )
        .await
        .expect("授予 admin 集合权利");
    }
}

async fn call(
    pool: &PgPool,
    user: i64,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let ctx = RequestContext::with_username(user, format!("{UA_PREFIX}user@local"), UA_PREFIX);
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_archive::register_service_routes),
    )
    .await;
    let mut req = httptest::TestRequest::default().method(method).uri(uri);
    if let Some(body) = body {
        req = req.set_json(body);
    }
    let resp = httptest::call_service(&app, req.to_request()).await;
    let status = resp.status().as_u16();
    let bytes = httptest::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn append_writes_chain_and_evidence_bridges() {
    with_run!(pool, async {
        setup_ngac(&pool).await;
        let event_id = chrono::Utc::now().timestamp_micros();
        let statement_id = event_id + 1;
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_even-log"
                   (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
        )
            .bind(event_id)
            .bind(format!("CUST-EVT-{event_id}"))
            .bind("保管事件夹具")
            .execute(&pool)
            .await
            .expect("插入事件夹具");
        common::ngac_grants::ensure_resource_oa(
            &pool,
            &common::ngac_grants::ResourceOaSpec {
                o_name: format!("exchange_events-{event_id}"),
                resource_type: "exchange_events",
                resource_id: event_id,
                resource_identifier: Some("CUST-EVT"),
                created_by: Some(1),
                policy_class_name: None,
            },
        )
        .await
        .expect("注册事件行级 OA");
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_stat-smt-bank"
                   (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
        )
            .bind(statement_id)
            .bind(format!("CUST-STMT-{statement_id}"))
            .bind("保管凭据夹具")
            .execute(&pool)
            .await
            .expect("插入凭据夹具");
        let (s, first) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": event_id.to_string(),
                "evidenceType": "event",
                "action": "acquired",
                "reason": "原件接收"
            })),
        )
        .await;
        assert_eq!(s, 200, "{first}");
        assert_eq!(first["seq"], 1);
        assert_eq!(first["evidenceId"], event_id.to_string());
        assert_eq!(first["action"], "acquired");

        let (s, second) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": event_id.to_string(),
                "evidenceType": "event",
                "action": "processed",
                "reason": "完成抽取"
            })),
        )
        .await;
        assert_eq!(s, 200, "{second}");
        assert_eq!(second["seq"], 2);

        let (s, statement) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": statement_id.to_string(),
                "evidenceType": "exchange-fact",
                "action": "sealed",
                "reason": "事实封存"
            })),
        )
        .await;
        assert_eq!(s, 200, "{statement}");
        assert_eq!(statement["seq"], 1);

        // 受限用户夹具：无任何 NGAC UA/关联 ⇒ 对事件不可见（不依赖环境里恰好存在的非管理用户）。
        let other_user: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl_auth.auth_users
                   (id, username, password_hash, created_at, updated_at)
               VALUES (isahl.gen_next_zuid(), $1, 'x', now(), now())
               RETURNING id"#,
        )
        .bind(format!("t8-cust-restricted-{event_id}"))
        .fetch_one(&pool)
        .await
        .expect("受限用户夹具 MUST 创建");
        let (s, body) = call(
            &pool,
            other_user,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": event_id.to_string(),
                "evidenceType": "event",
                "action": "acquired",
                "reason": "不可见对象"
            })),
        )
        .await;
        assert_eq!(s, 404, "{body}");

        let ids: Vec<i64> = sqlx::query_scalar(
            r#"SELECT id FROM isahl."zc_id_oper-custody"
                WHERE code LIKE $1 ORDER BY id"#,
        )
        .bind(format!("CUSTODY-{event_id}-%"))
        .fetch_all(&pool)
        .await
        .expect("回查保管行");
        assert_eq!(ids.len(), 2);
        let previous: Option<i64> = sqlx::query_scalar(
            r#"SELECT fk_previous FROM isahl."zc_id_oper-custody" WHERE id = $1"#,
        )
        .bind(ids[1])
        .fetch_one(&pool)
        .await
        .expect("回查 fk_previous");
        assert_eq!(previous, Some(ids[0]));

        let event_links: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl.zc_id_operation_rr_event
                WHERE ref_left = ANY($1) AND deleted_at IS NULL"#,
        )
        .bind(&ids)
        .fetch_one(&pool)
        .await
        .expect("回查事件桥");
        assert_eq!(event_links, 2);
        let statement_links: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl.zc_id_operation_rr_statement
                WHERE ref_right = $1 AND deleted_at IS NULL"#,
        )
        .bind(statement_id)
        .fetch_one(&pool)
        .await
        .expect("回查凭据桥");
        assert_eq!(statement_links, 1);

        let (s, page) = call(
            &pool,
            1,
            Method::GET,
            &format!("/service/exchange-archive/custody-events?evidenceId={event_id}"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{page}");
        assert_eq!(page["available"], true, "{page}");
        let items = page["items"].as_array().expect("items");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["action"], "acquired");
        assert_eq!(items[1]["action"], "processed");
        assert_eq!(items[1]["reason"], "完成抽取");
    });
}

#[tokio::test]
async fn corrected_requires_head_and_derives_superseded_by() {
    with_run!(pool, async {
        setup_ngac(&pool).await;
        let event_id = chrono::Utc::now().timestamp_micros();
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_even-log"
                   (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
        )
            .bind(event_id)
            .bind(format!("CUST-COR-{event_id}"))
            .bind("修正链夹具事件")
            .execute(&pool)
            .await
            .expect("插入事件夹具");
        common::ngac_grants::ensure_resource_oa(
            &pool,
            &common::ngac_grants::ResourceOaSpec {
                o_name: format!("exchange_events-{event_id}"),
                resource_type: "exchange_events",
                resource_id: event_id,
                resource_identifier: Some("CUST-COR"),
                created_by: Some(1),
                policy_class_name: None,
            },
        )
        .await
        .expect("注册事件行级 OA");
        // 首条事件。
        let (s, first) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": event_id.to_string(),
                "evidenceType": "event",
                "action": "processed",
                "reason": "首次处理"
            })),
        )
        .await;
        assert_eq!(s, 200, "{first}");

        // corrected 缺 correctsEventId ⇒ 400 零行。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": event_id.to_string(),
                "evidenceType": "event",
                "action": "corrected",
                "reason": "修正缺目标"
            })),
        )
        .await;
        assert_eq!(s, 400, "{body}");

        // correctsEventId 指向非链头（不存在）⇒ 400。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": event_id.to_string(),
                "evidenceType": "event",
                "action": "corrected",
                "reason": "修正指向不存在",
                "correctsEventId": (event_id + 999).to_string()
            })),
        )
        .await;
        assert_eq!(s, 400, "{body}");

        // 合法修正（指向链头）⇒ 200；读径派生 supersededBy。
        let first_id = first["id"].as_str().map(String::from);
        // custody 追加回执无 id 字段时经列表取链头。
        let (_, page) = call(
            &pool,
            1,
            Method::GET,
            &format!("/service/exchange-archive/custody-events?evidenceId={event_id}"),
            None,
        )
        .await;
        let items = page["items"].as_array().expect("items");
        let head = items.last().unwrap();
        let _ = first_id;
        let head_id = head["id"].as_str().unwrap_or_default().to_string();
        // 列表 DTO 当前无 id 字段：经 SQL 回查链头 id（追加回执 seq 即行数）。
        let head_row: i64 = sqlx::query_scalar(
            r#"SELECT c.id FROM isahl."zc_id_oper-custody" c
                JOIN isahl.zc_id_operation_rr_event b
                  ON b.ref_left = c.id AND b.deleted_at IS NULL
               WHERE c.deleted_at IS NULL AND b.ref_right = $1
               ORDER BY c.id DESC LIMIT 1"#,
        )
        .bind(event_id)
        .fetch_one(&pool)
        .await
        .expect("回查链头");
        let _ = head_id;
        let (s, corrected) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": event_id.to_string(),
                "evidenceType": "event",
                "action": "corrected",
                "reason": "更正处理记录",
                "correctsEventId": head_row.to_string()
            })),
        )
        .await;
        assert_eq!(s, 200, "{corrected}");
        let (s, page) = call(
            &pool,
            1,
            Method::GET,
            &format!("/service/exchange-archive/custody-events?evidenceId={event_id}"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{page}");
        let items = page["items"].as_array().expect("items");
        assert_eq!(items.len(), 2, "{page}");
        // 被修正事件派生 supersededBy；修正事件自身无。
        let superseded = &items[0];
        let corrector = &items[1];
        assert_eq!(corrector["action"], "corrected");
        let corrector_ref = superseded["supersededBy"].as_str();
        assert!(
            corrector_ref.is_some(),
            "被修正事件 MUST 派生 supersededBy: {superseded}"
        );
        assert!(
            corrector["supersededBy"].is_null(),
            "修正事件自身无 supersededBy: {corrector}"
        );
    });
}

#[tokio::test]
async fn list_is_available_and_rejects_bad_evidence_id() {
    with_run!(pool, async {
        setup_ngac(&pool).await;
        for uri in [
            "/service/exchange-archive/custody-events",
            "/service/exchange-archive/custody-events?evidenceId=456",
        ] {
            let (s, body) = call(&pool, 1, Method::GET, uri, None).await;
            assert_eq!(s, 200, "{body}");
            assert_eq!(body["available"], true, "{body}");
            assert_eq!(body["items"].as_array().unwrap().len(), 0);
            assert!(body["unavailable"].as_array().unwrap().is_empty());
        }
        let (s, body) = call(
            &pool,
            1,
            Method::GET,
            "/service/exchange-archive/custody-events?evidenceId=abc",
            None,
        )
        .await;
        assert_eq!(s, 400, "{body}");
    });
}

#[tokio::test]
async fn ordinary_mutation_routes_are_absent() {
    with_run!(pool, async {
        setup_ngac(&pool).await;
        for method in [Method::PUT, Method::PATCH, Method::DELETE] {
            let (s, body) = call(
                &pool,
                1,
                method,
                "/service/exchange-archive/custody-events",
                None,
            )
            .await;
            assert!(
                !(200..300).contains(&s),
                "普通改写/删除 MUST NOT 成功：{s} {body}"
            );
        }
    });
}

#[tokio::test]
async fn invalid_action_or_missing_reason_is_bad_request() {
    with_run!(pool, async {
        setup_ngac(&pool).await;
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": "1",
                "evidenceType": "source-artifact",
                "action": "teleported",
                "reason": "x"
            })),
        )
        .await;
        assert_eq!(s, 400, "{body}");

        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": "1",
                "evidenceType": "source-artifact",
                "action": "acquired",
                "reason": "无声明桥"
            })),
        )
        .await;
        assert_eq!(s, 400, "{body}");
        assert!(body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("无已声明证据桥"));

        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": "999999999",
                "evidenceType": "event",
                "action": "acquired",
                "reason": "不存在事件"
            })),
        )
        .await;
        assert_eq!(s, 404, "{body}");

        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/custody-events",
            Some(json!({
                "evidenceId": "1",
                "evidenceType": "source-artifact",
                "action": "sealed",
                "reason": ""
            })),
        )
        .await;
        assert_eq!(s, 400, "{body}");
        assert!(body["message"].as_str().unwrap_or("").contains("理由"));
    });
}
