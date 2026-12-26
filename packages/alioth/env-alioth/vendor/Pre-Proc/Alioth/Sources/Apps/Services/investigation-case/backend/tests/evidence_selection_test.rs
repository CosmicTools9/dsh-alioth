//! evidence_selection_test — 证据选材头 + 成员关系（change
//! `add-cta-investigation-evidence-loop` Task 8）。
//!
//! 覆盖（design D7 + delta「Case-scoped visibility and safe evidence selection」/
//! 「Append-only evidence custody」）：
//! 1. **草稿可建**：选材头落 `zc_id_prod-investigation`（`ES-` 码），案件绑定走
//!    `zc_id_production_rr_project`；返回 `status=draft`、`itemCount=0`。
//! 2. **成员关系可写**：risk/lead → `rr_event-evidence`，exchange-fact →
//!    `rr_smt-evidence`，artifact → `rr_bill-evidence`；reason 落 `comments`。
//!    `ref_right` 即所引用对象（自带定位/版本，不另存列）。
//! 3. **封存**：写 `zc_id_lifecycle_r_primary-status` → `ev-sealed`，返回 `sealed`。
//! 4. **读径显式可用性**：`itemsAvailable=true` / `sealAvailable=true` + `unavailable`。
//! 5. **可见性**：非可见案件 ⇒ 404（不泄露存在性）。
//!
//! 纪律：`common::testing` + 真实库；run 级唯一 id 段 + 串行 + 只清本 run。

use actix_web::dev::Service as _;
use actix_web::{http::Method, test as httptest, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;

const SEGMENT: i64 = 20_000;
const UA_PREFIX: &str = "t8-sel-";

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_170_000_000_000_000_000 + micros * 100_000
}

async fn purge_run(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for (sql, bounded) in [
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute
                WHERE created_by_id IN (SELECT id FROM isahl_auth.auth_users WHERE username LIKE 't8-sel-%')"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE o_name LIKE 't8-sel-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl."zc_id_prod-investigation_rr_event-evidence"
                WHERE ref_left IN (
                    SELECT id FROM isahl."zc_id_prod-investigation"
                     WHERE code LIKE 'ES-%' OR (id >= $1 AND id < $2))"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_prod-investigation_rr_smt-evidence"
                WHERE ref_left IN (
                    SELECT id FROM isahl."zc_id_prod-investigation"
                     WHERE code LIKE 'ES-%' OR (id >= $1 AND id < $2))"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_prod-investigation_rr_bill-evidence"
                WHERE ref_left IN (
                    SELECT id FROM isahl."zc_id_prod-investigation"
                     WHERE code LIKE 'ES-%' OR (id >= $1 AND id < $2))"#,
            true,
        ),
        (
            r#"DELETE FROM isahl.zc_id_bill WHERE code LIKE 'BILL-M8-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl.zc_id_production_rr_project
                WHERE ref_left IN (
                    SELECT id FROM isahl."zc_id_prod-investigation"
                     WHERE code LIKE 'ES-%' OR (id >= $1 AND id < $2))"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status"
                WHERE ref_left IN (
                    SELECT id FROM isahl."zc_id_prod-investigation"
                     WHERE code LIKE 'ES-%' OR (id >= $1 AND id < $2))"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_prod-investigation" WHERE code LIKE 'ES-%' OR (id >= $1 AND id < $2)"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_even-issue" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl.zc_id_event WHERE code LIKE 'EVT-M8-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl."zc_id_prjt-inte_ctrl-case" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 't8-sel-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 't8-sel-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.auth_users WHERE username LIKE 't8-sel-%'"#,
            false,
        ),
    ] {
        let mut step = ::common::testing::CleanupStep::new(sql);
        if bounded {
            step = step.id(base).id(hi);
        }
        ::common::testing::cleanup_steps(pool, &[step])
            .await
            .expect("清理本 run 夹具 MUST 成功（失败即红）");
    }
}

async fn ensure_selection_tables(pool: &PgPool) {
    for ddl in [
        r#"CREATE TABLE IF NOT EXISTS isahl."zc_id_prod-investigation" ()
           INHERITS (isahl.zc_id_production)"#,
        r#"CREATE TABLE IF NOT EXISTS isahl."zc_id_prod-investigation_rr_event-evidence" ()
           INHERITS (isahl.zc_id_lifecycle_rr_non_self)"#,
        r#"CREATE TABLE IF NOT EXISTS isahl."zc_id_prod-investigation_rr_smt-evidence" ()
           INHERITS (isahl.zc_id_lifecycle_rr_non_self)"#,
        r#"CREATE TABLE IF NOT EXISTS isahl."zc_id_prod-investigation_rr_bill-evidence" ()
           INHERITS (isahl.zc_id_lifecycle_rr_non_self)"#,
    ] {
        sqlx::query(ddl)
            .execute(pool)
            .await
            .expect("选材夹具表创建 MUST 成功");
    }
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stus-review" (id, code, notice, enable, flag)
           SELECT isahl.gen_next_zuid(), 'ev-sealed', '已封存', true, 'end'
           WHERE NOT EXISTS (
             SELECT 1 FROM isahl."zc_id_stus-review" WHERE code = 'ev-sealed' AND deleted_at IS NULL
           )"#,
    )
    .execute(pool)
    .await
    .expect("封存状态夹具 MUST 成功");
}

macro_rules! with_run {
    ($pool:ident, $base:ident, $body:expr) => {{
        let _serial = SERIAL.lock().await;
        let pool = connect_test_db().await;
        ensure_selection_tables(&pool).await;
        let base = run_base();
        purge_run(&pool, base).await;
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

async fn setup_ngac(pool: &PgPool) {
    common::ngac_grants::ensure_org_resource_coverage(
        pool,
        &[
            "evidence_selections".to_string(),
            "investigation_cases".to_string(),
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
    for rt in ["evidence_selections", "investigation_cases"] {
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

async fn insert_case(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prjt-inte_ctrl-case"
               (id, code, notice, comments,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, '选材案件', '摘要',
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'WW' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FBC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EY' AND deleted_at IS NULL),
                   1)"#,
    )
    .bind(id)
    .bind(format!("CASE-M8-{id}"))
    .execute(pool)
    .await
    .expect("插入案件夹具");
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
            .configure(alioth_service_investigation_case::register_service_routes),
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
async fn selection_items_and_seal_use_declared_relations() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let case = base + 1;
        insert_case(&pool, case).await;

        // 草稿：只落选材头。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/investigation-case/evidence-selections",
            Some(json!({
                "caseId": case.to_string(),
                "title": "资金链证据选材",
                "reason": "用于证明分拆资金流向"
            })),
        )
        .await;
        assert_eq!(s, 200, "{body}");
        let dto = &body["data"];
        let selection_id: i64 = dto["id"].as_str().unwrap().parse().unwrap();
        assert!(dto["code"].as_str().unwrap().starts_with("ES-"));
        assert_eq!(dto["status"], "draft");
        assert_eq!(dto["itemCount"], 0);
        assert_eq!(dto["caseId"], case.to_string());
        assert_eq!(dto["itemsAvailable"], true);
        assert_eq!(dto["sealAvailable"], true);
        assert!(!dto["unavailable"].as_array().unwrap().is_empty());

        // 不存在/不可见目标 ⇒ 404 且零关系行。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/evidence-selections/{selection_id}/items"),
            Some(json!({
                "resourceType": "risk",
                "id": (base + 999).to_string(),
                "reason": "不存在的事件"
            })),
        )
        .await;
        assert_eq!(s, 404, "{body}");
        let n: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_prod-investigation_rr_event-evidence"
                WHERE ref_left = $1 AND deleted_at IS NULL"#,
        )
        .bind(selection_id)
        .fetch_one(&pool)
        .await
        .expect("关系计数");
        assert_eq!(n, 0);

        // 支持项：risk → event-evidence 关系（真实载体 = even-issue 的 RF- 分区）。
        let finding = base + 3;
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_even-issue"
                   (id, code, notice, comments,
                    dk_scene, dk_factor, dk_function, created_by_id)
               VALUES ($1, $2, '风险发现', '夹具理由',
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FF' AND deleted_at IS NULL),
                   1)"#,
        )
        .bind(finding)
        .bind(format!("RF-{finding}"))
        .execute(&pool)
        .await
        .expect("插入风险发现夹具");
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/evidence-selections/{selection_id}/items"),
            Some(json!({
                "resourceType": "risk",
                "id": finding.to_string(),
                "reason": "命中分拆风险规则"
            })),
        )
        .await;
        assert_eq!(s, 200, "{body}");
        assert_eq!(body["data"]["itemCount"], 1);

        let bill = base + 4;
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_bill-check"
                   (id, code, notice, dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
        )
            .bind(bill)
            .bind(format!("BILL-M8-{bill}"))
            .bind("测试单据")
            .execute(&pool)
            .await
            .expect("插入单据夹具");
        // bill → bill-evidence 关系（右端 zc_id_bill 的已声明语义）。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/evidence-selections/{selection_id}/items"),
            Some(json!({
                "resourceType": "bill",
                "id": bill.to_string(),
                "reason": "票据与事实一致"
            })),
        )
        .await;
        assert_eq!(s, 200, "{body}");
        assert_eq!(body["data"]["itemCount"], 2);
        let bill_links: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_prod-investigation_rr_bill-evidence"
                WHERE ref_right = $1 AND deleted_at IS NULL"#,
        )
        .bind(bill)
        .fetch_one(&pool)
        .await
        .expect("单据关系计数");
        assert_eq!(bill_links, 1);
        // source-artifact / content-fragment 无已声明桥 ⇒ 显式 400（不再折叠进 bill 检查）。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/evidence-selections/{selection_id}/items"),
            Some(json!({
                "resourceType": "source-artifact",
                "id": bill.to_string(),
                "reason": "不得误挂 bill 桥"
            })),
        )
        .await;
        assert_eq!(s, 400, "{body}");
        assert!(
            body["message"]
                .as_str()
                .unwrap_or_default()
                .contains("CTA-MODEL-002"),
            "400 文案 MUST 点名模型申请: {body}"
        );
        // 未知字段（locator/version 专用列未落）⇒ 400 拒收，不静默丢弃。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/evidence-selections/{selection_id}/items"),
            Some(json!({
                "resourceType": "bill",
                "id": bill.to_string(),
                "reason": "重复项以校验未知字段",
                "locator": {"page": 2}
            })),
        )
        .await;
        assert_eq!(s, 400, "{body}");

        // 封存：写声明的 status 关系（ES-SEALED），不写 JSON。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/evidence-selections/{selection_id}/seal"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{body}");
        assert_eq!(body["data"]["status"], "sealed");
        assert_eq!(body["data"]["itemCount"], 2);
        let status_links: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_lifecycle_r_primary-status"
                WHERE ref_left = $1 AND deleted_at IS NULL"#,
        )
        .bind(selection_id)
        .fetch_one(&pool)
        .await
        .expect("封存状态关系计数");
        assert_eq!(status_links, 1);

        // 关系写入：项落 rr 表，reason 以纯文本写 comments。
        let comments: Option<String> = sqlx::query_scalar(
            r#"SELECT comments FROM isahl."zc_id_prod-investigation" WHERE id = $1"#,
        )
        .bind(selection_id)
        .fetch_one(&pool)
        .await
        .expect("选材头行");
        assert_eq!(comments.as_deref(), Some("用于证明分拆资金流向"));
        let item_reason: Option<String> = sqlx::query_scalar(
            r#"SELECT comments FROM isahl."zc_id_prod-investigation_rr_event-evidence"
                WHERE ref_left = $1 AND deleted_at IS NULL LIMIT 1"#,
        )
        .bind(selection_id)
        .fetch_one(&pool)
        .await
        .expect("选材项理由");
        assert_eq!(item_reason.as_deref(), Some("命中分拆风险规则"));
        let n: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_prod-investigation_rr_event-evidence"
                WHERE ref_left = $1 AND deleted_at IS NULL"#,
        )
        .bind(selection_id)
        .fetch_one(&pool)
        .await
        .expect("选材项关系行");
        assert_eq!(n, 1);
    });
}

#[tokio::test]
async fn list_reports_explicit_unavailability_not_silent_empty() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let case = base + 2;
        insert_case(&pool, case).await;
        let (s, _) = call(
            &pool,
            1,
            Method::POST,
            "/service/investigation-case/evidence-selections",
            Some(json!({
                "caseId": case.to_string(),
                "title": "空选材草稿",
                "reason": "待补充"
            })),
        )
        .await;
        assert_eq!(s, 200);

        let (s, list) = call(
            &pool,
            1,
            Method::GET,
            "/service/investigation-case/evidence-selections",
            None,
        )
        .await;
        assert_eq!(s, 200, "{list}");
        let data = &list["data"];
        assert_eq!(data["items"].as_array().unwrap().len(), 1);
        assert_eq!(data["itemsAvailable"], true);
        assert_eq!(data["sealAvailable"], true);
        let notes = data["unavailable"].as_array().unwrap();
        assert_eq!(notes.len(), 1, "{data}");
        assert!(notes
            .iter()
            .any(|n| n.as_str().unwrap_or("").contains("CTA-MODEL-003")));

        // 非可见案件 ⇒ 404（不泄露存在性）。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/investigation-case/evidence-selections",
            Some(json!({
                "caseId": (base + 999).to_string(),
                "title": "不可见案件",
                "reason": "猜测"
            })),
        )
        .await;
        assert_eq!(s, 404, "{body}");
    });
}
