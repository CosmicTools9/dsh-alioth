//! risk_disposition_test — 风险复核、站内处置与线索闭环（change
//! `add-cta-investigation-evidence-loop` Task 7）。
//!
//! 覆盖（design D6 + delta「Risk review and internal disposition lifecycle」/
//! 「Lead investigation and evidence relevance」/「Fact correction invalidates
//! dependent conclusions」）：
//! 1. **非法迁移 ⇒ 409**：声明状态机之外的迁移被拒绝，桥状态不变、无 timeline 事件。
//! 2. **理由强制**：已排除/已闭环/已失控/已升级无理由 ⇒ 400；带理由 ⇒ 状态桥推进 +
//!    timeline 迁移事件（操作者/时间）。
//! 3. **字典闸门 fail-closed**：目标状态 `zc_id_stus-event` 行未供给 ⇒ 409 且桥不变
//!    （运行期不建字典行）。
//! 4. **处置任务载体**：措施 `notice`、责任人 `fk_subject`、期限 `qk_period`
//!    （`zc_id_scal-date` 标量真值）、上游 `fk_parent`、timeline 明细；已确认风险同事务
//!    进处置中；缺责任人/期限 ⇒ 400；未确认风险 ⇒ 409；无任何外部执行调用。
//! 5. **失控/升级 ⇒ 线索与选材草稿入口**：响应标志为真但不自动建线索/结论。
//! 6. **线索来源可追溯且可见性求交**：来源逐项可见；不可见来源 ⇒ 404 且零行写入。
//! 7. **修正失效覆盖线索**：canonical 事实新版本 ⇒ 显式失效动作把引用该版本的线索
//!    标 `basis-changed`（DependentRegistry 已接入 `lead`）。
//!
//! 纪律：`common::testing` + 真实库；run 级唯一 id 段 + 串行 + 成功/失败均只清本 run
//! （`DT-`/`LD-` 码前缀为本 suite 独占；字典夹具按精确段界）；禁 TRUNCATE。

use actix_web::dev::Service as _;
use actix_web::{http::Method, test as httptest, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;

const SEGMENT: i64 = 20_000;
const UA_PREFIX: &str = "t7-disp-";

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_160_000_000_000_000_000 + micros * 100_000
}

/// 只清本 run（独占码前缀 + 段界）；禁止 TRUNCATE。
async fn purge_run(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for (sql, bounded) in [
        (
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status"
                WHERE ref_left IN (SELECT id FROM isahl."zc_id_task-commission" WHERE code LIKE 'DT-%')"#,
            false,
        ),
        (
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status"
                WHERE ref_left IN (SELECT id FROM isahl."zc_id_even-issue" WHERE code LIKE 'LD-%' OR code LIKE 'RF-%')"#,
            false,
        ),
        (
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left >= $1 AND ref_left < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute
                WHERE created_by_id IN (SELECT id FROM isahl_auth.auth_users WHERE username LIKE 't7-disp-%')"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE o_name LIKE 't7-disp-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl."zc_id_task-commission" WHERE code LIKE 'DT-%' OR (id >= $1 AND id < $2)"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_even-issue" WHERE code LIKE 'LD-%' OR (id >= $1 AND id < $2)"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_prjt-inte_ctrl-case" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl.zc_id_event WHERE code LIKE 'M7-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl."zc_id_even-log" WHERE code LIKE 'M7-%' OR (id >= $1 AND id < $2)"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_scal-date" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            // 恢复被 fail-closed 用例软删的 ns 种子状态行（`seed-alioth-risk-status.sql`，
            // id 落 `zc_id_stus-event` 表码 120 空间）；夹具自插行不在该空间，仍由段界清理负责。
            r#"UPDATE isahl."zc_id_stus-event" s SET deleted_at = NULL, deleted_by_id = NULL
                WHERE s.code LIKE 'risk-%' AND s.deleted_at IS NOT NULL AND (s.id >> 48) = 120
                  AND NOT EXISTS (SELECT 1 FROM isahl."zc_id_stus-event" l
                                   WHERE l.code = s.code AND l.deleted_at IS NULL)"#,
            false,
        ),
        (
            r#"DELETE FROM isahl."zc_id_stus-event" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_stus-task" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_cate-issue" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_prohibition WHERE o_name LIKE 't7-disp-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 't7-disp-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 't7-disp-%'"#,
            false,
        ),
        // 审计行先于用户删除（audit_logs.user_id FK 引用 auth_users；服务写径会产生审计行）
        (
            r#"DELETE FROM isahl_audit.audit_logs WHERE user_id IN (SELECT id FROM isahl_auth.auth_users WHERE username LIKE 't7-disp-%')"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.auth_users WHERE username LIKE 't7-disp-%'"#,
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

macro_rules! with_run {
    ($pool:ident, $base:ident, $body:expr) => {{
        let _serial = SERIAL.lock().await;
        let pool = connect_test_db().await;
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

// ── 夹具 ─────────────────────────────────────────────────────────────────────

async fn setup_ngac(pool: &PgPool) {
    common::ngac_grants::ensure_org_resource_coverage(
        pool,
        &[
            "risk_findings".to_string(),
            "disposition_tasks".to_string(),
            "leads".to_string(),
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
    for rt in [
        "risk_findings",
        "disposition_tasks",
        "leads",
        "investigation_cases",
    ] {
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

async fn insert_status(pool: &PgPool, id: i64, code: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stus-event"
               (id, code, notice, enable, flag, created_by_id, updated_by_id)
           VALUES ($1, $2, $2, true, 'doing', 1, 1) ON CONFLICT DO NOTHING"#,
    )
    .bind(id)
    .bind(code)
    .execute(pool)
    .await
    .expect("插入风险状态字典夹具");
}

/// 让某状态码在用例期间"未供给"：软删其现行。标准流程的 ns 种子套件会供给 `risk-*` 九行
/// （`seed-alioth-risk-status.sql`），验证 fail-closed 的用例须自行制造缺行；
/// `purge_run` 统一恢复，用例失败也不会把缺行留给后续用例。
async fn hide_status_row(pool: &PgPool, code: &str) {
    ::common::testing::cleanup_exec!(
        pool,
        r#"UPDATE isahl."zc_id_stus-event" SET deleted_at = NOW(), deleted_by_id = 1
            WHERE code = $1 AND deleted_at IS NULL"#,
        code
    )
    .expect("软删目标状态字典行");
}

async fn insert_task_status(pool: &PgPool, id: i64, code: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stus-task" (id, code, notice, flag, created_by_id, updated_by_id)
           VALUES ($1, $2, $2, 'start', 1, 1) ON CONFLICT DO NOTHING"#,
    )
    .bind(id)
    .bind(code)
    .execute(pool)
    .await
    .expect("插入任务状态字典夹具");
}

async fn insert_category(pool: &PgPool, id: i64, code: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_cate-issue"
               (id, code, notice, enable, created_by_id, updated_by_id)
           VALUES ($1, $2, $2, true, 1, 1) ON CONFLICT DO NOTHING"#,
    )
    .bind(id)
    .bind(code)
    .execute(pool)
    .await
    .expect("插入风险类别字典夹具");
}

/// 直插风险发现行（`RF-` 码；静态坐标；对象 timeline）并落初始状态桥。
async fn insert_finding(pool: &PgPool, id: i64, status_code: Option<&str>, input_fact_ids: &[i64]) {
    let ids: Vec<String> = input_fact_ids.iter().map(|v| v.to_string()).collect();
    let timeline = json!({
        "ruleKind": "amount-splitting",
        "ruleVersion": 1,
        "inputFactIds": ids,
    });
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-issue"
               (id, code, notice, comments, timeline,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, '风险发现', '夹具理由', $3,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FF' AND deleted_at IS NULL),
                   1)"#,
    )
    .bind(id)
    .bind(format!("RF-{id}"))
    .bind(&timeline)
    .execute(pool)
    .await
    .expect("插入风险发现夹具");
    if let Some(code) = status_code {
        let status_id: i64 = sqlx::query_scalar(
            r#"SELECT id FROM isahl."zc_id_stus-event" WHERE code = $1 LIMIT 1"#,
        )
        .bind(code)
        .fetch_one(pool)
        .await
        .expect("状态夹具行必须存在（测试先插字典）");
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status"
                   (ref_left, ref_right, notice, created_by_id)
               VALUES ($1, $2, '状态流转', 1)
               ON CONFLICT (ref_left) DO UPDATE SET ref_right = EXCLUDED.ref_right"#,
        )
        .bind(id)
        .bind(status_id)
        .execute(pool)
        .await
        .expect("写风险初始状态桥");
    }
}

async fn insert_case(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prjt-inte_ctrl-case"
               (id, code, notice, comments,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, '夹具案件', '摘要',
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'WW' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FBC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EY' AND deleted_at IS NULL),
                   1)"#,
    )
    .bind(id)
    .bind(format!("CASE-M7-{id}"))
    .execute(pool)
    .await
    .expect("插入案件夹具");
}

async fn insert_fact(pool: &PgPool, id: i64, code: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, timeline, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, '事实', $3,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL),
                   1)"#,
    )
    .bind(id)
    .bind(code)
    .bind(json!([{"at": "2026-02-01T08:00:00Z", "step": 1, "label": code}]))
    .execute(pool)
    .await
    .expect("插入 canonical 事实夹具");
}

/// 处置期限标量夹具（显式段内 id ⇒ scalar 服务按 date 命中，清理按段界）。
async fn insert_due_date(pool: &PgPool, id: i64, date: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_scal-date" (id, notice, date, mark, created_by_id)
           VALUES ($1, '处置期限', $2::timestamptz, $3::numeric, 1)"#,
    )
    .bind(id)
    .bind(date)
    .bind("20260301")
    .execute(pool)
    .await
    .expect("插入期限标量夹具");
}

async fn current_status(pool: &PgPool, finding_id: i64) -> Option<String> {
    sqlx::query_scalar(
        r#"SELECT st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps
             JOIN isahl."zc_id_stus-event" st ON st.id = ps.ref_right
            WHERE ps.ref_left = $1 AND ps.deleted_at IS NULL"#,
    )
    .bind(finding_id)
    .fetch_optional(pool)
    .await
    .expect("读状态桥")
}

async fn finding_timeline(pool: &PgPool, finding_id: i64) -> Value {
    sqlx::query_scalar(
        r#"SELECT COALESCE(timeline, '{}'::jsonb) FROM isahl."zc_id_even-issue" WHERE id = $1"#,
    )
    .bind(finding_id)
    .fetch_one(pool)
    .await
    .expect("读发现 timeline")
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

// ── 1) 状态机：非法迁移 / 理由强制 / 字典闸门 ───────────────────────────────

#[tokio::test]
async fn illegal_transition_is_rejected_without_state_change() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let finding = base + 1;
        insert_status(&pool, base + 10, "risk-pending-review").await;
        insert_finding(&pool, finding, Some("risk-pending-review"), &[]).await;

        // pending-review → closed 不在声明状态机内 ⇒ 409。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/risk-findings/{finding}/transitions"),
            Some(json!({"toStatus": "risk-closed", "reason": "越级"})),
        )
        .await;
        assert_eq!(s, 409, "{body}");
        assert_eq!(
            current_status(&pool, finding).await.as_deref(),
            Some("risk-pending-review"),
            "非法迁移 MUST NOT 改变状态桥"
        );
        assert!(finding_timeline(&pool, finding)
            .await
            .get("transitions")
            .is_none());

        // 未知状态码 ⇒ 400（早于任何写入）。
        let (s, _) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/risk-findings/{finding}/transitions"),
            Some(json!({"toStatus": "risk-bogus"})),
        )
        .await;
        assert_eq!(s, 400);
    });
}

#[tokio::test]
async fn decision_reason_is_mandatory_and_recorded() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let finding = base + 2;
        insert_status(&pool, base + 10, "risk-pending-review").await;
        insert_status(&pool, base + 11, "risk-dismissed").await;
        insert_finding(&pool, finding, Some("risk-pending-review"), &[]).await;

        // 已排除无理由 ⇒ 400，桥不变。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/risk-findings/{finding}/transitions"),
            Some(json!({"toStatus": "risk-dismissed", "reason": "   "})),
        )
        .await;
        assert_eq!(s, 400, "{body}");
        assert_eq!(
            current_status(&pool, finding).await.as_deref(),
            Some("risk-pending-review")
        );

        // 带理由 ⇒ 状态桥推进 + timeline 迁移事件（操作者/时间）。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/risk-findings/{finding}/transitions"),
            Some(json!({"toStatus": "risk-dismissed", "reason": "证据不足，排除"})),
        )
        .await;
        assert_eq!(s, 200, "{body}");
        assert_eq!(body["data"]["fromStatus"], "risk-pending-review");
        assert_eq!(body["data"]["toStatus"], "risk-dismissed");
        assert_eq!(
            current_status(&pool, finding).await.as_deref(),
            Some("risk-dismissed")
        );
        let timeline = finding_timeline(&pool, finding).await;
        let transitions = timeline["transitions"].as_array().expect("迁移事件数组");
        assert_eq!(transitions.len(), 1);
        assert_eq!(transitions[0]["from"], "risk-pending-review");
        assert_eq!(transitions[0]["to"], "risk-dismissed");
        assert_eq!(transitions[0]["reason"], "证据不足，排除");
        assert!(transitions[0]["at"].as_str().unwrap().contains('T'));
        assert!(transitions[0]["actor"].as_str().unwrap().contains("user:1"));
    });
}

#[tokio::test]
async fn missing_status_dictionary_row_fails_closed() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let finding = base + 3;
        insert_status(&pool, base + 10, "risk-confirmed").await;
        // 目标状态字典行置为未供给（种子套件会供给 `risk-controlling`，本用例自行软删）。
        hide_status_row(&pool, "risk-controlling").await;
        insert_finding(&pool, finding, Some("risk-confirmed"), &[]).await;

        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/risk-findings/{finding}/transitions"),
            Some(json!({"toStatus": "risk-controlling"})),
        )
        .await;
        assert_eq!(s, 409, "{body}");
        assert!(
            body["message"].as_str().unwrap_or("").contains("未供给"),
            "错误必须显式披露字典缺失：{body}"
        );
        assert_eq!(
            current_status(&pool, finding).await.as_deref(),
            Some("risk-confirmed"),
            "字典缺失 MUST NOT 伪造状态推进"
        );
    });
}

// ── 2) 处置任务 ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn disposition_task_carries_owner_deadline_and_advances_state() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let finding = base + 4;
        insert_status(&pool, base + 10, "risk-confirmed").await;
        insert_status(&pool, base + 11, "risk-controlling").await;
        insert_task_status(&pool, base + 30, "TASK-PENDING").await;
        insert_due_date(&pool, base + 40, "2026-03-01T00:00:00Z").await;
        insert_finding(&pool, finding, Some("risk-confirmed"), &[]).await;

        // 缺期限 ⇒ 400（处置任务必须记录期限）。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/risk-findings/{finding}/dispositions"),
            Some(json!({"measure": "限制账户交易", "owner": "1"})),
        )
        .await;
        assert_eq!(s, 400, "{body}");

        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/risk-findings/{finding}/dispositions"),
            Some(json!({
                "measure": "限制账户交易",
                "owner": "1",
                "dueAt": "2026-03-01",
                "detail": "会同开户行核实资金来源",
                "followUpAt": "2026-03-08T00:00:00Z"
            })),
        )
        .await;
        assert_eq!(s, 200, "{body}");
        let dto = &body["data"];
        let task_id: i64 = dto["id"].as_str().unwrap().parse().unwrap();
        assert!(dto["code"].as_str().unwrap().starts_with("DT-"));
        assert_eq!(dto["status"], "TASK-PENDING");
        assert!(dto["statusResolved"].as_bool().unwrap());
        assert_eq!(dto["dueAt"], "2026-03-01");

        // 载体列：措施 notice、责任人 fk_subject、上游 fk_parent、期限标量日期真值。
        let (notice, owner, parent, period_mark): (String, i64, i64, String) = sqlx::query_as(
            r#"SELECT t.notice, t.fk_subject, t.fk_parent,
                      to_char(d.date AT TIME ZONE 'UTC', 'YYYY-MM-DD')
                 FROM isahl."zc_id_task-commission" t
                 JOIN isahl."zc_id_scal-date" d ON d.id = t.qk_period
                WHERE t.id = $1"#,
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("处置任务载体行");
        assert_eq!(notice, "限制账户交易");
        assert_eq!(owner, 1);
        assert_eq!(parent, finding);
        assert_eq!(period_mark, "2026-03-01");
        let timeline: Value = sqlx::query_scalar(
            r#"SELECT timeline FROM isahl."zc_id_task-commission" WHERE id = $1"#,
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(timeline["measure"], "限制账户交易");
        assert_eq!(timeline["riskFindingId"], finding.to_string());
        assert_eq!(timeline["followUpAt"], "2026-03-08T00:00:00Z");

        // 已确认风险同事务进处置中（状态桥 + timeline 事件）。
        assert_eq!(
            current_status(&pool, finding).await.as_deref(),
            Some("risk-controlling")
        );
        let timeline = finding_timeline(&pool, finding).await;
        assert_eq!(timeline["transitions"][0]["to"], "risk-controlling");

        // 列表读径可见该任务。
        let (s, list) = call(
            &pool,
            1,
            Method::GET,
            &format!("/service/investigation-case/risk-findings/{finding}/dispositions"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{list}");
        assert_eq!(list["data"].as_array().unwrap().len(), 1);
    });
}

#[tokio::test]
async fn disposition_rejected_for_unconfirmed_risk() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let finding = base + 5;
        insert_status(&pool, base + 10, "risk-pending-review").await;
        insert_finding(&pool, finding, Some("risk-pending-review"), &[]).await;

        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/risk-findings/{finding}/dispositions"),
            Some(json!({"measure": "核实", "owner": "1", "dueAt": "2026-03-01"})),
        )
        .await;
        assert_eq!(s, 409, "{body}");
        let count: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_task-commission" WHERE code LIKE 'DT-%'"#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 0, "拒绝的动作 MUST NOT 留下任务行");
    });
}

// ── 3) 失控/升级 → 线索与选材入口 ───────────────────────────────────────────

#[tokio::test]
async fn lost_control_opens_lead_and_selection_entry_without_auto_creation() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let finding = base + 6;
        insert_status(&pool, base + 10, "risk-confirmed").await;
        insert_status(&pool, base + 11, "risk-lost-control").await;
        insert_finding(&pool, finding, Some("risk-confirmed"), &[]).await;

        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            &format!("/service/investigation-case/risk-findings/{finding}/transitions"),
            Some(json!({"toStatus": "risk-lost-control", "reason": "涉案资金已转出，失去控制"})),
        )
        .await;
        assert_eq!(s, 200, "{body}");
        assert_eq!(body["data"]["leadEligible"], true);
        assert_eq!(body["data"]["selectionDraftEligible"], true);

        // 入口只给标志：不自动生成线索或法律结论。
        let leads: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_even-issue" WHERE code LIKE 'LD-%'"#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leads, 0, "迁移 MUST NOT 自动创建线索");
    });
}

// ── 4) 线索：来源可见性求交 + 载体 ──────────────────────────────────────────

#[tokio::test]
async fn lead_records_visible_sources_and_rejects_invisible_ones() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let case = base + 7;
        let finding = base + 8;
        let fact = base + 9;
        let invisible_fact = base + 12;
        insert_status(&pool, base + 10, "risk-confirmed").await;
        insert_status(&pool, base + 11, "lead-verifying").await;
        insert_category(&pool, base + 13, "risk-lead").await;
        insert_case(&pool, case).await;
        insert_finding(&pool, finding, Some("risk-confirmed"), &[]).await;
        insert_fact(&pool, fact, "M7-FACT-A").await;
        insert_fact(&pool, invisible_fact, "M7-FACT-B").await;

        // 非 admin 调查员：只对 fact 授予行读（invisible_fact 无行 OA）。
        let investigator = base + 100;
        sqlx::query(
            r#"INSERT INTO isahl_auth.auth_users
                   (id, username, password_hash, is_active, created_at, updated_at)
               VALUES ($1, $2, 'x', true, NOW(), NOW())"#,
        )
        .bind(investigator)
        .bind(format!("{UA_PREFIX}user@local"))
        .execute(&pool)
        .await
        .expect("建调查员用户夹具");
        let ua = format!("{UA_PREFIX}investigator");
        sqlx::query(
            r#"INSERT INTO isahl_auth.ngac_user_attribute
                   (id, o_name, fk_policy_class, created_at, updated_at, created_by_id)
               SELECT isahl.gen_next_zuid(), $1,
                      (SELECT fk_policy_class FROM isahl_auth.ngac_user_attribute
                        WHERE o_name = 'admin' AND deleted_at IS NULL LIMIT 1),
                      NOW(), NOW(), 1
                WHERE NOT EXISTS (SELECT 1 FROM isahl_auth.ngac_user_attribute WHERE o_name = $1 AND deleted_at IS NULL)"#,
        )
        .bind(&ua)
        .execute(&pool)
        .await
        .expect("建调查员 UA");
        sqlx::query(
            r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
                   (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
                   SELECT isahl.gen_next_zuid(), $1, $2, ua.id, NOW(), 1
                     FROM isahl_auth.ngac_user_attribute ua
                    WHERE ua.o_name = $1 AND ua.deleted_at IS NULL
                      AND NOT EXISTS (
                            SELECT 1 FROM isahl_auth.ngac_user_rr_attribute r
                             WHERE r.fk_user = $2 AND r.fk_user_attribute = ua.id AND r.deleted_at IS NULL)"#,
        )
        .bind(&ua)
        .bind(investigator)
        .execute(&pool)
        .await
        .expect("挂接调查员用户");
        for rt in [
            "leads",
            "risk_findings",
            "exchange_events",
            "investigation_cases",
        ] {
            common::ngac_grants::grant_rights(&pool, rt, 0, &ua, &["read", "create"])
                .await
                .expect("授予调查员集合权利");
        }
        common::ngac_grants::ensure_resource_oa(
            &pool,
            &common::ngac_grants::ResourceOaSpec {
                o_name: format!("{UA_PREFIX}fact-{fact}"),
                resource_type: "exchange_events",
                resource_id: fact,
                resource_identifier: Some("exchange_events"),
                created_by: Some(1),
                policy_class_name: Some("default"),
            },
        )
        .await
        .expect("事实行 OA");
        common::ngac_grants::grant_rights(&pool, "exchange_events", fact, &ua, &["read"])
            .await
            .expect("授予事实行读");
        // 案件与风险行级可见（集合关联已把可见集收窄为行 OA 授予集）。
        for (rt, rid) in [("investigation_cases", case), ("risk_findings", finding)] {
            common::ngac_grants::ensure_resource_oa(
                &pool,
                &common::ngac_grants::ResourceOaSpec {
                    o_name: format!("{UA_PREFIX}{rt}-{rid}"),
                    resource_type: rt,
                    resource_id: rid,
                    resource_identifier: Some(rt),
                    created_by: Some(1),
                    policy_class_name: Some("default"),
                },
            )
            .await
            .expect("行 OA");
            common::ngac_grants::grant_rights(&pool, rt, rid, &ua, &["read"])
                .await
                .expect("授予行读");
        }

        // 正常创建：案件 + 风险 + 可见事实来源。
        let (s, body) = call(
            &pool,
            investigator,
            Method::POST,
            "/service/investigation-case/leads",
            Some(json!({
                "caseId": case.to_string(),
                "title": "追查对手方账户链条",
                "summary": "同一日多笔分拆流入",
                "categoryCode": "risk-lead",
                "riskFindingId": finding.to_string(),
                "sources": [
                    {"resourceType": "exchange_events", "id": fact.to_string(), "version": "v1", "note": "命中交易"},
                    {"resourceType": "risk_findings", "id": finding.to_string()}
                ],
                "notes": "下一步调取开户资料",
                "nextAction": "调取对手方开户资料"
            })),
        )
        .await;
        assert_eq!(s, 200, "{body}");
        let dto = &body["data"];
        assert!(dto["code"].as_str().unwrap().starts_with("LD-"));
        assert_eq!(dto["caseId"], case.to_string());
        assert_eq!(dto["sources"].as_array().unwrap().len(), 2);
        assert_eq!(dto["categoryResolved"], true);
        assert_eq!(dto["statusResolved"], true);

        // 不可见事实来源 ⇒ 404 且零行写入。
        let (s, body) = call(
            &pool,
            investigator,
            Method::POST,
            "/service/investigation-case/leads",
            Some(json!({
                "caseId": case.to_string(),
                "title": "猜测性扩查",
                "sources": [{"resourceType": "exchange_events", "id": invisible_fact.to_string()}]
            })),
        )
        .await;
        assert_eq!(s, 404, "{body}");
        let count: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_even-issue" WHERE code LIKE 'LD-%'"#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1, "拒绝的线索 MUST NOT 落行");

        // 列表：可见线索。
        let (s, list) = call(
            &pool,
            investigator,
            Method::GET,
            &format!("/service/investigation-case/leads?caseId={case}"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{list}");
        assert_eq!(list["data"].as_array().unwrap().len(), 1);
        assert_eq!(list["data"][0]["sources"].as_array().unwrap().len(), 2);
    });
}

// ── 5) 修正失效覆盖线索 ─────────────────────────────────────────────────────

#[tokio::test]
async fn basis_invalidation_marks_dependent_lead() {
    with_run!(pool, base, async {
        let superseded = base + 20;
        let replacement = base + 21;
        let lead_id = base + 22;
        insert_fact(&pool, superseded, "M7-V1").await;
        insert_fact(&pool, replacement, "M7-V1").await;
        let timeline = json!({
            "kind": "lead",
            "sources": [{"resourceType": "exchange_events", "id": superseded.to_string()}]
        });
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_even-issue"
                   (id, code, notice, timeline,
                    dk_scene, dk_factor, dk_function, created_by_id)
               VALUES ($1, $2, '线索', $3,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHA' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FA' AND deleted_at IS NULL),
                       1)"#,
        )
        .bind(lead_id)
        .bind(format!("LD-{lead_id}"))
        .bind(&timeline)
        .execute(&pool)
        .await
        .expect("插入线索夹具");

        let summary =
            alioth_service_investigation_case::basis_invalidation::invalidate_dependents_tx(
                &pool,
                superseded,
                replacement,
                1,
            )
            .await
            .expect("显式失效动作");
        let lead_mark = summary
            .marked
            .iter()
            .find(|m| m.kind == "lead")
            .expect("lead 依赖行型必须已注册为 active");
        assert_eq!(lead_mark.ids, vec![lead_id]);

        let updated: Value =
            sqlx::query_scalar(r#"SELECT timeline FROM isahl."zc_id_even-issue" WHERE id = $1"#)
                .bind(lead_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(updated["basisStatus"], "basis-changed");
        assert_eq!(
            updated["basisChanged"]["supersededId"],
            superseded.to_string()
        );
        assert_eq!(
            updated["basisChanged"]["replacementId"],
            replacement.to_string()
        );
    });
}
