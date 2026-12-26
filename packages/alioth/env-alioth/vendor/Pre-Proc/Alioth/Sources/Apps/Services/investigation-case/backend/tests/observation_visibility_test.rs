//! 派生案件观察测试（真实 DB + 真实 NGAC 授权 + 注册路由）。
//!
//! 覆盖：同一 canonical 事实随筛选进出、不可见事实永不泄露、无成员/剖写入、响应标注
//! `view: observation` 与回显筛选、ID 字符串。
//! 纪律：run 级唯一 id 段 + 串行 + 只清本 run（禁 TRUNCATE / `#[sqlx::test]`）。

use actix_web::dev::Service as _;
use actix_web::{test as httptest, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::Value;
use sqlx::PgPool;

const SEGMENT: i64 = 20_000;
const DDL_UA_PREFIX: &str = "m3b-obs-";

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_200_000_000_000_000_000 + micros * 100_000
}

async fn purge(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for sql in [
        r#"DELETE FROM isahl.zc_id_event WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl."zc_id_scal-date" WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl."zc_id_scal-amount" WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE fk_resource >= $1 AND fk_resource < $2"#,
        r#"DELETE FROM isahl_auth.ngac_prohibition WHERE o_name LIKE 'm3b-obs-%'"#,
        r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 'm3b-obs-%'"#,
        r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 'm3b-obs-%'"#,
        r#"DELETE FROM isahl_auth.auth_users WHERE username LIKE 'm3b-obs-%'"#,
        r#"DELETE FROM isahl."zc_id_prjt-inte_ctrl-case" WHERE id >= $1 AND id < $2"#,
    ] {
        let mut step = ::common::testing::CleanupStep::new(sql);
        if sql.contains("$1") {
            step = step.id(base).id(hi);
        }
        ::common::testing::cleanup_steps(pool, &[step])
            .await
            .expect("清理观察测试夹具");
    }
}

async fn insert_scalar(pool: &PgPool, id: i64, table: &'static str, mark: &str) {
    let sql = match table {
        "date" => {
            r#"INSERT INTO isahl."zc_id_scal-date" (id, mark, created_at, updated_at, created_by_id) VALUES ($1, $2::numeric, NOW(), NOW(), 1)"#
        }
        _ => {
            r#"INSERT INTO isahl."zc_id_scal-amount" (id, mark, created_at, updated_at, created_by_id) VALUES ($1, $2::numeric, NOW(), NOW(), 1)"#
        }
    };
    sqlx::query(sql)
        .bind(id)
        .bind(mark)
        .execute(pool)
        .await
        .expect("插入标量真值");
}

/// 插一条 canonical 事实（测试夹具；生产写径 = `materialize_exchange_fact`）。
async fn insert_canonical_fact(
    pool: &PgPool,
    id: i64,
    code: &str,
    date_id: Option<i64>,
    subject: Option<i64>,
    amount_id: Option<i64>,
    amount_mark: Option<&str>,
) {
    let timeline = match amount_id {
        Some(a) => serde_json::json!([{
            "at": "2026-01-05T09:00:00Z",
            "step": 1,
            "label": code,
            "amountId": a.to_string()
        }]),
        None => serde_json::json!([{"at": "2026-01-05T09:00:00Z", "step": 1, "label": code}]),
    };
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, qk_date, fk_subject, timeline,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL),
                   1)"#,
    )
    .bind(id)
    .bind(code)
    .bind(format!("事实 {code}"))
    .bind(date_id)
    .bind(subject)
    .bind(&timeline)
    .execute(pool)
    .await
    .expect("插入 canonical 事实");
    if let (Some(a), Some(mark)) = (amount_id, amount_mark) {
        insert_scalar(pool, a, "amount", mark).await;
    }
}

/// 建专用 UA + 挂接用户 + 集合读授权；返回 UA 名。
async fn setup_investigator(pool: &PgPool, base: i64, user_id: i64) -> String {
    let ua = format!("{DDL_UA_PREFIX}investigator-{base}");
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
    .execute(pool)
    .await
    .expect("建观察 UA");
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
    .bind(user_id)
    .bind(&ua)
    .execute(pool)
    .await
    .expect("挂接观察用户");
    for rt in ["exchange_events", "subjects", "exchange_places", "files"] {
        common::ngac_grants::grant_rights(pool, rt, 0, &ua, &["read"])
            .await
            .expect("授予集合读");
    }
    ua
}

async fn call_observation(
    pool: &PgPool,
    user: i64,
    case_id: i64,
    query: &str,
    visible: Option<&str>,
) -> (u16, Value) {
    let ctx = RequestContext::with_username(user, "m3b-obs@test.local", "m3b-obs");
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
    let uri =
        format!("/service/investigation-case/investigation-cases/{case_id}/observation{query}");
    let mut req = httptest::TestRequest::get().uri(&uri);
    if let Some(v) = visible {
        req = req.insert_header(("X-Visible-Ids", v));
    }
    let resp = httptest::call_service(&app, req.to_request()).await;
    let status = resp.status().as_u16();
    let bytes = httptest::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn fact_ids(body: &Value) -> Vec<String> {
    body["facts"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|r| r["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn observation_filters_gate_canonical_facts_and_never_leak_hidden() {
    let pool = connect_test_db().await;
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;

    // 非 admin 身份（现有库用户均挂 admin UA ⇒ 三态 resolver 会短路为 None）。
    let user: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl_auth.auth_users (id, username, created_at, updated_at)
           VALUES (isahl.gen_next_zuid(), $1, NOW(), NOW()) RETURNING id"#,
    )
    .bind(format!("m3b-obs-{base}"))
    .fetch_one(&pool)
    .await
    .expect("建非 admin 测试用户");
    let ua = setup_investigator(&pool, base, user).await;

    // 案件行：可见（base+90，挂 OA + 授权）与不可见（base+91，无 OA/授权）。
    for case_id in [base + 90, base + 91] {
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_prjt-inte_ctrl-case"
                   (id, code, notice, dk_scene, dk_factor, dk_function, created_by_id)
               VALUES ($1, $2, $3,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'WW' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FBC' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EY' AND deleted_at IS NULL),
                       1)"#,
        )
        .bind(case_id)
        .bind(format!("M3B-CASE-{case_id}"))
        .bind(format!("观察案件 {case_id}"))
        .execute(&pool)
        .await
        .expect("插入案件夹具");
    }
    common::ngac_grants::ensure_resource_oa(
        &pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("m3b-obs-case-{}", base + 90),
            resource_type: "investigation_cases",
            resource_id: base + 90,
            resource_identifier: Some("investigation_cases"),
            created_by: Some(1),
            policy_class_name: Some("default"),
        },
    )
    .await
    .expect("注册可见案件 OA");
    common::ngac_grants::grant_rights(&pool, "investigation_cases", base + 90, &ua, &["read"])
        .await
        .expect("授予案件读");
    let case_rows_before: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_prjt-inte_ctrl-case" WHERE id >= $1 AND id < $2"#,
    )
    .bind(base)
    .bind(base + SEGMENT)
    .fetch_one(&pool)
    .await
    .expect("案卷行数基线");

    // 两条可见事实 + 一条隐藏事实（不授权）。
    let date_a = base + 1;
    let date_b = base + 2;
    insert_scalar(&pool, date_a, "date", "20260105").await;
    insert_scalar(&pool, date_b, "date", "20260205").await;
    let fact_a = base + 11;
    let fact_b = base + 12;
    let fact_hidden = base + 13;
    insert_canonical_fact(
        &pool,
        fact_a,
        "M3B-A",
        Some(date_a),
        None,
        Some(base + 21),
        Some("100"),
    )
    .await;
    insert_canonical_fact(
        &pool,
        fact_b,
        "M3B-B",
        Some(date_b),
        None,
        Some(base + 22),
        Some("9000"),
    )
    .await;
    insert_canonical_fact(
        &pool,
        fact_hidden,
        "M3B-HIDDEN",
        Some(date_a),
        None,
        Some(base + 23),
        Some("100"),
    )
    .await;
    // 多步多金额：单步 100 + 单步 9000；区间 [200,1000] 不得因跨步取反例而命中。
    let fact_multi = base + 14;
    insert_scalar(&pool, base + 24, "amount", "100").await;
    insert_scalar(&pool, base + 25, "amount", "9000").await;
    let timeline_multi = serde_json::json!([
        {"at": "2026-01-05T09:00:00Z", "step": 1, "label": "M3B-MULTI", "amountId": (base + 24).to_string()},
        {"at": "2026-01-05T09:10:00Z", "step": 2, "label": "M3B-MULTI", "amountId": (base + 25).to_string()}
    ]);
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, qk_date, timeline,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, 'M3B-MULTI', '多金额事实', $2, $3,
                   (SELECT id FROM isahl.zc_id_scene WHERE code='TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code='FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code='↓_EP' AND deleted_at IS NULL), 1)"#,
    )
    .bind(fact_multi)
    .bind(date_a)
    .bind(&timeline_multi)
    .execute(&pool)
    .await
    .expect("插入多金额事实");
    // 同标量正例：多步事实中一步 500 落在 [200,1000] ⇒ 必须命中（证明多步事实参与判定）。
    let fact_multi_hit = base + 15;
    insert_scalar(&pool, base + 26, "amount", "500").await;
    let timeline_hit = serde_json::json!([
        {"at": "2026-01-05T09:00:00Z", "step": 1, "label": "M3B-MULTI-HIT", "amountId": (base + 26).to_string()},
        {"at": "2026-01-05T09:10:00Z", "step": 2, "label": "M3B-MULTI-HIT"}
    ]);
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, qk_date, timeline,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, 'M3B-MULTI-HIT', '多金额命中事实', $2, $3,
                   (SELECT id FROM isahl.zc_id_scene WHERE code='TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code='FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code='↓_EP' AND deleted_at IS NULL), 1)"#,
    )
    .bind(fact_multi_hit)
    .bind(date_a)
    .bind(&timeline_hit)
    .execute(&pool)
    .await
    .expect("插入多金额命中事实");

    // 行 OA MUST 先存在，行级 read 授权才能落到 association（逐行：可见事实才有 OA）。
    for id in [fact_a, fact_b] {
        common::ngac_grants::ensure_resource_oa(
            &pool,
            &common::ngac_grants::ResourceOaSpec {
                o_name: format!("m3b-obs-fact-{id}"),
                resource_type: "exchange_events",
                resource_id: id,
                resource_identifier: Some("exchange_events"),
                created_by: Some(1),
                policy_class_name: Some("default"),
            },
        )
        .await
        .expect("注册事实行 OA");
        common::ngac_grants::grant_rights(&pool, "exchange_events", id, &ua, &["read"])
            .await
            .expect("授予行读");
    }

    // N3：先 ensure OA 再 grant（否则 association 落空）。
    common::ngac_grants::ensure_resource_oa(
        &pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("m3b-obs-fact-{fact_multi}"),
            resource_type: "exchange_events",
            resource_id: fact_multi,
            resource_identifier: Some("exchange_events"),
            created_by: Some(1),
            policy_class_name: Some("default"),
        },
    )
    .await
    .expect("注册多金额事实 OA");
    common::ngac_grants::grant_rights(&pool, "exchange_events", fact_multi, &ua, &["read"])
        .await
        .expect("授予多金额事实行读");
    common::ngac_grants::ensure_resource_oa(
        &pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("m3b-obs-fact-{fact_multi_hit}"),
            resource_type: "exchange_events",
            resource_id: fact_multi_hit,
            resource_identifier: Some("exchange_events"),
            created_by: Some(1),
            policy_class_name: Some("default"),
        },
    )
    .await
    .expect("注册命中事实 OA");
    common::ngac_grants::grant_rights(&pool, "exchange_events", fact_multi_hit, &ua, &["read"])
        .await
        .expect("授予命中事实行读");

    // 无筛选：可见两条，隐藏事实不出现。
    let (s, body) = call_observation(&pool, user, base + 90, "", None).await;
    assert_eq!(s, 200, "{body}");
    assert_eq!(body["view"], "observation");
    let all = fact_ids(&body);
    assert!(all.contains(&fact_a.to_string()), "{all:?}");
    assert!(all.contains(&fact_b.to_string()), "{all:?}");
    assert!(
        !all.contains(&fact_hidden.to_string()),
        "隐藏事实 MUST NOT 泄露: {all:?}"
    );
    assert_eq!(body["case_id"], (base + 90).to_string());

    // 金额上限：只有 A（隐藏事实金额也匹配，但仍不得出现）。
    let (s, body) = call_observation(
        &pool,
        user,
        base + 90,
        "?amount_min=50&amount_max=1000",
        None,
    )
    .await;
    assert_eq!(s, 200, "{body}");
    let ids = fact_ids(&body);
    assert!(ids.contains(&fact_a.to_string()), "{body}");
    // 多步事实的 100 步落在 [50,1000] ⇒ 合法命中；9000 事实不命中。
    assert!(ids.contains(&fact_multi.to_string()), "{body}");
    assert!(ids.contains(&fact_multi_hit.to_string()), "{body}");
    assert!(!ids.contains(&fact_b.to_string()), "{body}");
    assert_eq!(body["filters"]["amount_range"][0], 50.0);
    assert_eq!(body["filters"]["amount_range"][1], 1000.0);

    // 金额下限：只有 B。
    let (s, body) = call_observation(
        &pool,
        user,
        base + 90,
        "?amount_min=5000&amount_max=100000",
        None,
    )
    .await;
    assert_eq!(s, 200, "{body}");
    let high = fact_ids(&body);
    assert!(high.contains(&fact_b.to_string()), "{body}");
    // 多步事实的 9000 步落在区间 ⇒ 合法命中；100/500 步不命中。
    assert!(high.contains(&fact_multi.to_string()), "{body}");
    assert!(!high.contains(&fact_a.to_string()), "{body}");
    assert!(!high.contains(&fact_multi_hit.to_string()), "{body}");

    // 时间窗：1 月只命中 A。
    let (s, body) = call_observation(
        &pool,
        user,
        base + 90,
        "?from=2026-01-01&to=2026-01-31",
        None,
    )
    .await;
    assert_eq!(s, 200, "{body}");
    let jan = fact_ids(&body);
    assert!(jan.contains(&fact_a.to_string()), "{body}");
    assert!(
        !jan.contains(&fact_b.to_string()),
        "2 月事实 MUST 被时间窗排除: {body}"
    );

    // 无成员/观察写入：观察前后案卷表行数不变（夹具行本身不计入写入）。
    let case_rows_after: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_prjt-inte_ctrl-case" WHERE id >= $1 AND id < $2"#,
    )
    .bind(base)
    .bind(base + SEGMENT)
    .fetch_one(&pool)
    .await
    .expect("案卷行数");
    assert_eq!(
        case_rows_after, case_rows_before,
        "观察请求 MUST NOT 写案件行"
    );
    let bridge_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM isahl.zc_id_subjects_rr_account WHERE ref_left >= $1 AND ref_left < $2")
            .bind(base)
            .bind(base + SEGMENT)
            .fetch_one(&pool)
            .await
            .expect("关系行数");
    assert_eq!(bridge_rows, 0, "观察请求 MUST NOT 写成员/关系行");

    // 未知 value_type / 未建模筛选项：显式 400（不静默忽略）。
    let (s, _) = call_observation(&pool, user, base + 90, "?value_types=nope", None).await;
    assert_eq!(s, 400);
    let (s, _) = call_observation(&pool, user, base + 90, "?direction=inflow", None).await;
    assert_eq!(s, 400);

    // N1：admin/bootstrap（visible_ids=None）必须走「无约束」分支 ⇒ 不可见案件也 200。
    let admin: i64 =
        sqlx::query_scalar("SELECT id FROM isahl_auth.auth_users WHERE username = 'isahl' LIMIT 1")
            .fetch_one(&pool)
            .await
            .expect("admin 用户 isahl");
    let (s_admin, body_admin) = call_observation(&pool, admin, base + 91, "", None).await;
    assert_eq!(s_admin, 200, "admin 无约束分支应可读: {body_admin}");

    // I1：facets 才是输出面；value_types（交换价值类型）非空 ⇒ 400 不当 facets。
    let (s, body) = call_observation(&pool, user, base + 90, "?facets=facts", None).await;
    assert_eq!(s, 200, "{body}");
    assert_eq!(body["facets"], serde_json::json!(["facts"]));
    assert_eq!(body["filters"]["facets"], serde_json::json!(["facts"]));
    let (s, _) = call_observation(&pool, user, base + 90, "?value_types=exchange", None).await;
    assert_eq!(s, 400, "value_types 非空 MUST 400");

    // I6：account 已建模但观察派生未接线 ⇒ fail-closed 400。
    let (s, _) = call_observation(&pool, user, base + 90, "?account_scope=1", None).await;
    assert_eq!(s, 400, "account_scope 非空 MUST 400（未接线）");

    // I2：多金额事实在 [200,1000] 下 MUST NOT 命中（同标量行比较）。
    let (s, body) = call_observation(
        &pool,
        user,
        base + 90,
        "?amount_min=200&amount_max=1000",
        None,
    )
    .await;
    assert_eq!(s, 200, "{body}");
    assert!(
        !fact_ids(&body).contains(&fact_multi.to_string()),
        "跨步金额 MUST NOT 命中: {body}"
    );
    assert!(
        fact_ids(&body).contains(&fact_multi_hit.to_string()),
        "同标量区间正例 MUST 命中: {body}"
    );
    assert!(
        !fact_ids(&body).contains(&fact_a.to_string()),
        "100 不在 [200,1000]: {body}"
    );

    // C3：无 header 语义 —— 不存在 ⇒ 404；存在但不可见 ⇒ 404；可见 ⇒ 200（上方已断言）。
    let (s, _) = call_observation(&pool, user, base + 99, "", None).await;
    assert_eq!(s, 404, "不存在的案件 MUST 404（无 header）");
    let (s, _) = call_observation(&pool, user, base + 91, "", None).await;
    assert_eq!(s, 404, "不可见案件 MUST 404（无 header）");
    // 低层显式空可见集仍作为附加约束（保留）。

    purge(&pool, base).await;
    pool.close().await;
}
