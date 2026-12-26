//! investigation-case 案件 CRUD 契约测试（真实 DB + 注册路由 + 注入上下文）。
//!
//! 覆盖：真实建/读/改、字段映射（notice→name / comments→summary / 标量引用 / 附件数组）、
//! id 字符串、父案件与附件往返、`COALESCE` 键级 patch、行级可见性（X-Visible-Ids）。
//! 纪律：run 级唯一 id 段 + 同进程串行 + 只清本 run（禁 TRUNCATE / `#[sqlx::test]`）。

use actix_web::dev::Service as _;
use actix_web::{http::Method, test as httptest, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_100_000_000_000_000_000 + micros * 100_000
}

async fn purge(pool: &PgPool, _base: i64) {
    // 案件 id 由 gen_next_zuid 生成（不落在 run 段内）⇒ 以本文件的 code 前缀清理。
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_prjt-inte_ctrl-case" WHERE code LIKE 'M39-%'"#
    )
    .expect("清理案件夹具");
    // 行 OA：只清已无对应案件行的孤儿锚点（不越界删除他测/他域 OA）。
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl_auth.ngac_object_attribute oa
    WHERE oa.resource_type = 'investigation_cases'
      AND oa.o_name LIKE 'investigation_cases-%'
      AND NOT EXISTS (
            SELECT 1 FROM isahl."zc_id_prjt-inte_ctrl-case" c WHERE c.id = oa.fk_resource)"#
    )
    .expect("清理案件孤儿 OA");
    // 本文件夹具：prohibition → 用户↔UA 链接 → UA（删除顺序满足外键）。
    for sql in [
        r#"DELETE FROM isahl_auth.ngac_prohibition WHERE o_name LIKE 'm39-case-%'"#,
        r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 'm39-case-%'"#,
        r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 'm39-case-%'"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql).expect("清理案件 NGAC 夹具");
    }
}

fn ctx_for(user_id: i64) -> RequestContext {
    RequestContext::with_username(user_id, "m39-case@test.local", "m39-case")
}

/// 生产同源注册：集合 OA（`ensure_org_resource_coverage`，Gateway 启动期同一实现）
/// + admin UA 写授权（`grant_rights`，NGAC 写入单源）。
async fn setup_ngac(pool: &PgPool) {
    common::ngac_grants::ensure_org_resource_coverage(pool, &["investigation_cases".to_string()])
        .await
        .expect("注册 investigation_cases 集合 OA");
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
    .bind(format!("m39-case-admin-1-{ua}"))
    .bind(ua)
    .execute(pool)
    .await
    .expect("挂接 admin UA");
    common::ngac_grants::grant_rights(
        pool,
        "investigation_cases",
        0,
        "admin",
        &["create", "read", "update", "delete"],
    )
    .await
    .expect("授予 admin 写权利");
}

/// 真实注册路由调用；`visible` = None 不注入 RLS 头。
async fn call(
    pool: &PgPool,
    user: i64,
    method: Method,
    uri: &str,
    body: Option<Value>,
    visible: Option<&str>,
) -> (u16, Value) {
    let ctx = ctx_for(user);
    let visible = visible.map(str::to_string);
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
    if let Some(v) = visible {
        req = req.insert_header(("X-Visible-Ids", v));
    }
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
async fn create_read_update_roundtrip_maps_fields() {
    let pool = connect_test_db().await;
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;
    setup_ngac(&pool).await;

    // 父案件先建（fk_parent 往返）。
    let (s, parent) = call(
        &pool,
        1,
        Method::POST,
        "/service/investigation-case/investigation-cases",
        Some(json!({"code": "M39-PARENT", "name": "母案件", "summary": "父级摘要"})),
        None,
    )
    .await;
    assert!(s == 200 || s == 201, "{parent}");
    let parent_id: i64 = parent["id"]
        .as_str()
        .expect("id MUST be string")
        .parse()
        .unwrap();

    let (s, body) = call(
        &pool,
        1,
        Method::POST,
        "/service/investigation-case/investigation-cases",
        Some(json!({
            "code": "M39-CASE-1",
            "name": "内控案件一",
            "summary": "涉嫌金额分拆",
            "launcher": 1,
            "group": 1,
            "category": 1,
            "progress": 1,
            "health": 1,
            "priority": 1,
            "amount": 1,
            "parent": parent["id"],
            "timeline": [{"at": "2026-01-01T00:00:00Z", "step": 1, "label": "受案"}],
            "attachments": [parent["id"], 9_000_000_000_000_000_001_i64],
            "operated_by": 1
        })),
        None,
    )
    .await;
    assert!(s == 200 || s == 201, "create 失败: {body}");
    let id_str = body["id"].as_str().expect("id MUST be string token");
    let id: i64 = id_str.parse().unwrap();
    assert!(id > 0);
    assert_eq!(body["name"], "内控案件一");
    assert_eq!(body["summary"], "涉嫌金额分拆");
    assert_eq!(body["parent"], parent["id"]);
    assert_eq!(body["attachments"][0], parent["id"]);
    assert_eq!(body["timeline"][0]["label"], "受案");

    // 真实库列映射（notice/comments/fk_parent/ak_attachment）。
    let (notice, comments, fk_parent, ak, operated_by): (
        String,
        String,
        Option<i64>,
        Option<Vec<i64>>,
        Option<i64>,
    ) = sqlx::query_as(
        r#"SELECT notice, comments, fk_parent, ak_attachment, operated_by_id
                 FROM isahl."zc_id_prjt-inte_ctrl-case" WHERE id = $1"#,
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("回查案件行");
    assert_eq!(notice, "内控案件一");
    assert_eq!(comments, "涉嫌金额分拆");
    assert_eq!(fk_parent, Some(parent_id));
    assert_eq!(
        ak.as_deref(),
        Some(&[parent_id, 9_000_000_000_000_000_001_i64][..])
    );
    // `operated_by` 键 → `operated_by_id` 落库（键名与 Rust/TS DTO 一致）。
    assert_eq!(operated_by, Some(1));

    // 读单条。
    let (s, got) = call(
        &pool,
        1,
        Method::GET,
        &format!("/service/investigation-case/investigation-cases/{id_str}"),
        None,
        None,
    )
    .await;
    assert!(s == 200 || s == 201, "{got}");
    let got = &got["data"];
    assert_eq!(got["id"], id_str);

    // 键级 patch：只改 summary，其余保留。
    let (s, updated) = call(
        &pool,
        1,
        Method::PUT,
        &format!("/service/investigation-case/investigation-cases/{id_str}"),
        Some(json!({"summary": "补充：跨文档矛盾"})),
        None,
    )
    .await;
    assert!(s == 200 || s == 201, "{updated}");
    let updated = &updated["data"];
    assert_eq!(updated["summary"], "补充：跨文档矛盾");
    assert_eq!(updated["name"], "内控案件一");
    assert_eq!(updated["parent"], parent["id"]);

    // 列表按 keyword 过滤（notice 搜索列）。
    let (s, list) = call(
        &pool,
        1,
        Method::GET,
        "/service/investigation-case/investigation-cases?search=M39-CASE-1",
        None,
        None,
    )
    .await;
    assert!(s == 200 || s == 201, "{list}");
    let items = list["data"]["items"].as_array().expect("list.data.items");
    assert_eq!(items.len(), 1, "{list}");
    assert_eq!(items[0]["id"], id_str);

    purge(&pool, base).await;
    pool.close().await;
}

/// 行级可见性（真实授权推导）：两个真实 auth 用户 —— A 经专用 UA 获得 create/read/update，
/// B 无任何 UA 链接。可见集由生产解析器 `accessible_resource_ids` / `resolve_visible_ids`
/// 派生（PEP 同源），HTTP 面用派生结果作 `X-Visible-Ids`；不手工编造可见集作为主证明。
#[tokio::test]
async fn row_visibility_hides_cases_outside_visible_set() {
    let pool = connect_test_db().await;
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;
    setup_ngac(&pool).await;

    // 两个真实用户（镜像库可能已给他方测试挂过 UA ⇒ 以 prohibition 保证 B 的否定路径）。
    let user_a: i64 = sqlx::query_scalar("SELECT MIN(id) FROM isahl_auth.auth_users")
        .fetch_one(&pool)
        .await
        .expect("MUST 存在真实用户 A");
    let user_b: i64 = sqlx::query_scalar("SELECT MAX(id) FROM isahl_auth.auth_users")
        .fetch_one(&pool)
        .await
        .expect("MUST 存在真实用户 B");
    assert_ne!(user_a, user_b, "需要两个不同真实用户");

    // 专用 UA + 真实 association（生产命中路径：UA → 集合 OA → 权利）。
    let ua = format!("m39-case-investigator-{base}");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_attribute
               (id, o_name, fk_policy_class, created_at, updated_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1,
                  (SELECT fk_policy_class FROM isahl_auth.ngac_user_attribute
                    WHERE o_name = 'admin' AND deleted_at IS NULL LIMIT 1),
                  NOW(), NOW(), 1
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_user_attribute
                 WHERE o_name = $1 AND deleted_at IS NULL)"#,
    )
    .bind(&ua)
    .execute(&pool)
    .await
    .expect("建专用 UA");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, $2, ua.id, NOW(), 1
             FROM isahl_auth.ngac_user_attribute ua
            WHERE ua.o_name = $3 AND ua.deleted_at IS NULL
              AND NOT EXISTS (
                    SELECT 1 FROM isahl_auth.ngac_user_rr_attribute r
                     WHERE r.fk_user = $2 AND r.fk_user_attribute = ua.id
                       AND r.deleted_at IS NULL)"#,
    )
    .bind(format!("{ua}-assign"))
    .bind(user_a)
    .bind(&ua)
    .execute(&pool)
    .await
    .expect("挂接用户 A 到专用 UA");
    common::ngac_grants::grant_rights(
        &pool,
        "investigation_cases",
        0,
        &ua,
        &["create", "read", "update"],
    )
    .await
    .expect("授予专用 UA 集合权利");

    // B 的否定面：独立 UA + 行级 prohibition（deny-overrides，生产判定同一路径）。
    let blocked_ua = format!("m39-case-blocked-{base}");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_attribute
               (id, o_name, fk_policy_class, created_at, updated_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1,
                  (SELECT fk_policy_class FROM isahl_auth.ngac_user_attribute
                    WHERE o_name = 'admin' AND deleted_at IS NULL LIMIT 1),
                  NOW(), NOW(), 1
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_user_attribute
                 WHERE o_name = $1 AND deleted_at IS NULL)"#,
    )
    .bind(&blocked_ua)
    .execute(&pool)
    .await
    .expect("建 B 的 UA");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, $2, ua.id, NOW(), 1
             FROM isahl_auth.ngac_user_attribute ua
            WHERE ua.o_name = $3 AND ua.deleted_at IS NULL
              AND NOT EXISTS (
                    SELECT 1 FROM isahl_auth.ngac_user_rr_attribute r
                     WHERE r.fk_user = $2 AND r.fk_user_attribute = ua.id
                       AND r.deleted_at IS NULL)"#,
    )
    .bind(format!("{blocked_ua}-assign"))
    .bind(user_b)
    .bind(&blocked_ua)
    .execute(&pool)
    .await
    .expect("挂接用户 B");

    // A 建案（真实授权写入径）。
    let (s, body) = call(
        &pool,
        user_a,
        Method::POST,
        "/service/investigation-case/investigation-cases",
        Some(json!({"code": "M39-RLS", "name": "跨用户案件"})),
        None,
    )
    .await;
    assert!(s == 200 || s == 201, "A 建案失败: {body}");
    let id: i64 = body["id"].as_str().unwrap().parse().unwrap();
    let id_s = id.to_string();

    // 行 OA 由通用 create 注册（NGAC 锚点 MUST 存在）。
    let oa: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl_auth.ngac_object_attribute
            WHERE resource_type = 'investigation_cases' AND fk_resource = $1 AND deleted_at IS NULL"#,
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("回查案件行 OA");
    assert_eq!(oa, 1, "create MUST 注册 investigation_cases 行 OA");

    // 行 OA id（prohibition 的目标对象）。
    let oa_id: i64 = sqlx::query_scalar(
        r#"SELECT id FROM isahl_auth.ngac_object_attribute
            WHERE resource_type = 'investigation_cases' AND fk_resource = $1 AND deleted_at IS NULL"#,
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("回查行 OA id");
    let blocked_ua_id: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name = $1 AND deleted_at IS NULL",
    )
    .bind(format!("m39-case-blocked-{base}"))
    .fetch_one(&pool)
    .await
    .expect("回查 B 的 UA");
    let right_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_access_right WHERE o_name = ANY(ARRAY['read','update'])",
    )
    .fetch_all(&pool)
    .await
    .expect("解析权利 id");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_prohibition
               (id, o_name, fk_user_attribute, fk_object_attribute, ak_access_rights, is_active,
                created_at, updated_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, $2, $3, $4, TRUE, NOW(), NOW(), 1
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_prohibition
                 WHERE fk_user_attribute = $2 AND fk_object_attribute = $3 AND is_active)"#,
    )
    .bind(format!("m39-case-proh-{base}"))
    .bind(blocked_ua_id)
    .bind(oa_id)
    .bind(&right_ids)
    .execute(&pool)
    .await
    .expect("插入 B 的行级 prohibition");

    // 生产解析器派生可见集。
    let visible_a =
        common::ngac_org::accessible_resource_ids(&pool, user_a, "investigation_cases", "read")
            .await
            .expect("A 可见集");
    let visible_b =
        common::ngac_org::accessible_resource_ids(&pool, user_b, "investigation_cases", "read")
            .await
            .expect("B 可见集");
    assert!(
        visible_a.contains(&id),
        "授权用户可见集 MUST 含该行（creator/grant 派生）: {visible_a:?}"
    );
    assert!(
        !visible_b.contains(&id),
        "未授权用户可见集 MUST NOT 含该行: {visible_b:?}"
    );

    // PEP 编排语义（admin/bootstrap 捷径）同样不得让 B 看见该行。
    let scope_b =
        common::ngac_org::resolve_visible_ids(&pool, user_b, "investigation_cases", "read")
            .await
            .expect("B 判定");
    if let Some(ids) = &scope_b.visible_ids {
        assert!(!ids.contains(&id), "B 判定可见集 MUST NOT 含该行: {ids:?}");
    }

    let join_ids = |ids: &[i64]| {
        if ids.is_empty() {
            "none".to_string()
        } else {
            ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
        }
    };
    let header_a = join_ids(&visible_a);
    let header_b = join_ids(&visible_b);

    // 授权用户：单条 200。
    let (s, got) = call(
        &pool,
        user_a,
        Method::GET,
        &format!("/service/investigation-case/investigation-cases/{id_s}"),
        None,
        Some(&header_a),
    )
    .await;
    assert!(s == 200 || s == 201, "授权用户应 200: {got}");

    // 未授权用户：单条 404（不得泄露存在性）。
    let (s, _) = call(
        &pool,
        user_b,
        Method::GET,
        &format!("/service/investigation-case/investigation-cases/{id_s}"),
        None,
        Some(&header_b),
    )
    .await;
    assert_eq!(s, 404, "未授权用户 MUST 404");

    // 未授权用户：列表为空集。
    let (s, list) = call(
        &pool,
        user_b,
        Method::GET,
        "/service/investigation-case/investigation-cases?search=M39-RLS",
        None,
        Some(&header_b),
    )
    .await;
    assert!(s == 200 || s == 201);
    assert_eq!(
        list["data"]["items"].as_array().map(|v| v.len()),
        Some(0),
        "{list}"
    );

    // 低层过滤独立验证（显式 header，仅作过滤层测试，不承担授权推导证明）。
    let (s, _) = call(
        &pool,
        user_a,
        Method::GET,
        &format!("/service/investigation-case/investigation-cases/{id_s}"),
        None,
        Some("none"),
    )
    .await;
    assert_eq!(s, 404, "显式空可见集 MUST 404");

    purge(&pool, base).await;
    pool.close().await;
}
