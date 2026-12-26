//! future-forecast 精度全装配集成测试（change `fix-cta-architecture-deepening` Task 2 / M39）。
//!
//! 契约（`cta-exchange-epignosys` §Forecast accuracy uses one coherent linked-event assembly）：
//! - 同一 `forecast_linked_events` 的 `(id, qk_date)` projection 同时驱动日期指标与 causal count；
//! - 重复 forecast link 保留 multiplicity（同 `(ref_left, ref_right)` 靠 `qk_period` 区分；
//!   表上有 `(ref_left, ref_right, COALESCE(qk_period, -1)) WHERE deleted_at IS NULL` 唯一索引）；
//! - causal 行不倍增 event 日期行（计数走事件 id 集，不 JOIN 日期行）；
//! - `scenario_accuracy` 与注册路由的三态可见性（空集零行 / 子集先过滤 / 缺键全量）与未知
//!   scenario 404（而非零值 accuracy DTO）。
//!
//! 数据治理：合成 id 落在小整数区（业务 id 由 `gen_next_uid` 生成 ≥ 2^48），run 级唯一；
//! 每个用例自建自清（含断言 panic 路径），只删本 run 的 id，禁止 TRUNCATE。

use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use actix_web::dev::Service;
use actix_web::{test, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use common::visibility::{predicate_for, RlsPredicate};
use serde_json::Value;
use sqlx::PgPool;

use alioth_service_future_forecast::models::{
    CreateForecastLinkRequest, CreateForecastScenarioRequest, UpdateForecastLinkRequest,
    UpdateForecastScenarioRequest,
};
use alioth_service_future_forecast::repositories::{
    causal_link_count_for_events, forecast_linked_events, forecast_standard_rows,
    ForecastLinkRepository, ForecastScenarioRepository,
};
use alioth_service_future_forecast::services::{
    compute_accuracy, scenario_accuracy, visible_event_inputs,
};
use common::AliothError;
use crud::AliothRepository;

/// 聚合输入的资源类型（与 handler 及组合根声明一致）。
const TYPE_EXCHANGE_EVENTS: &str = "exchange_events";
/// 审计归属：系统保留小整数身份（测试无登录用户）。
const AUDIT_USER_ID: i64 = 1;
/// 日期真值（`zc_id_scal-date.mark`，yyyymmdd 数值）——本 run 自建的标量日期行。
const MARK_BEFORE: i64 = 20_260_101;
const MARK_DEADLINE: i64 = 20_260_201;
const MARK_AFTER: i64 = 20_260_301;
const MARK_OTHER: i64 = 20_251_201;

/// 本 run 的合成 id 域（每用例一个互不重叠的 100 宽区间）。
#[derive(Debug, Clone, Copy)]
struct RunIds {
    scenario: i64,
    /// 从未插入的 scenario（未知 id 404 判据）。
    absent_scenario: i64,
    e0: i64,
    e1: i64,
    e2: i64,
    e3: i64,
    e4: i64,
    /// 从未插入的事件（link 事件端缺失判据）。
    missing_event: i64,
    l0: i64,
    l1: i64,
    l2: i64,
    l3: i64,
    l4: i64,
    l5: i64,
    l6: i64,
    r0: i64,
    r1: i64,
    r2: i64,
    r3: i64,
    r4: i64,
    /// 本 run 的 `zc_id_scal-date` 行：截止、早于截止、晚于截止、软删事件、其他事件。
    deadline: i64,
    date_before: i64,
    date_after: i64,
    date_soft: i64,
    date_other: i64,
}

impl RunIds {
    /// `salt` 区分同一毫秒内先后启动的用例（每块 100 宽，互不重叠）。
    fn new(salt: i64) -> Self {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("系统时钟早于 UNIX_EPOCH")
            .as_millis() as i64;
        let base = 20_000_000 + (millis % 100_000) * 1_000 + salt * 100;
        Self {
            scenario: base + 1,
            absent_scenario: base + 2,
            e0: base + 10,
            e1: base + 11,
            e2: base + 12,
            e3: base + 13,
            e4: base + 14,
            missing_event: base + 19,
            l0: base + 20,
            l1: base + 21,
            l2: base + 22,
            l3: base + 23,
            l4: base + 24,
            l5: base + 25,
            l6: base + 26,
            r0: base + 30,
            r1: base + 31,
            r2: base + 32,
            r3: base + 33,
            r4: base + 34,
            deadline: base + 40,
            date_before: base + 41,
            date_after: base + 42,
            date_soft: base + 43,
            date_other: base + 44,
        }
    }

    /// 实体行（scenario + event 域），用于按 ref 兜底清理。
    fn entities(&self) -> Vec<i64> {
        vec![
            self.scenario,
            self.absent_scenario,
            self.e0,
            self.e1,
            self.e2,
            self.e3,
            self.e4,
            self.missing_event,
        ]
    }

    /// 关系行（link + causal），用于按 id 清理。
    fn own_rows(&self) -> Vec<i64> {
        vec![
            self.l0, self.l1, self.l2, self.l3, self.l4, self.l5, self.l6, self.r0, self.r1,
            self.r2, self.r3, self.r4,
        ]
    }

    /// 本 run 的标量日期行（自建自清）。
    fn dates(&self) -> Vec<i64> {
        vec![
            self.deadline,
            self.date_before,
            self.date_after,
            self.date_soft,
            self.date_other,
        ]
    }
}

/// 只清本 run：关系行先删（按 id 或引用的本 run 实体 id），再删事件、情景与标量日期行。
async fn cleanup(pool: &PgPool, ids: &RunIds) -> Result<(), sqlx::Error> {
    let entities = ids.entities();
    let rows = ids.own_rows();
    let dates = ids.dates();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_event_rr_reason"
           WHERE id = ANY($1) OR ref_left = ANY($2) OR ref_right = ANY($2)"#,
        &rows,
        &entities
    )?;
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_plan_rr_event"
           WHERE id = ANY($1) OR ref_left = ANY($2) OR ref_right = ANY($2)"#,
        &rows,
        &entities
    )?;
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl.zc_id_event WHERE id = ANY($1)"#,
        &entities
    )?;
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl.zc_id_plan WHERE id = ANY($1)"#,
        &entities
    )?;
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_scal-date" WHERE id = ANY($1)"#,
        &dates
    )?;
    Ok(())
}

/// 清理守卫：成功路径显式 [`Self::finish`]，断言 panic 时由 `Drop` 在独立线程 + 独立
/// runtime 上兜底清理（本 run 数据自清；清理失败只打印，不覆盖原始 panic）。
struct CleanupGuard {
    pool: PgPool,
    ids: RunIds,
    armed: bool,
}

impl CleanupGuard {
    async fn arm(pool: &PgPool, ids: RunIds) -> Self {
        // 幂等起点：上次崩溃残留的同 id 行先清掉。
        cleanup(pool, &ids).await.expect("预清理本 run 残留");
        Self {
            pool: pool.clone(),
            ids,
            armed: true,
        }
    }

    async fn finish(&mut self) {
        cleanup(&self.pool, &self.ids)
            .await
            .expect("清理本 run 数据");
        self.armed = false;
    }
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let pool = self.pool.clone();
        let ids = self.ids;
        let joined = std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                eprintln!("[accuracy_test] 清理 runtime 构建失败（ids {ids:?}）");
                return;
            };
            if let Err(err) = runtime.block_on(cleanup(&pool, &ids)) {
                eprintln!("[accuracy_test] 本 run 清理失败（ids {ids:?}）：{err}");
            }
        })
        .join();
        if joined.is_err() {
            eprintln!("[accuracy_test] 清理线程 panic（ids {ids:?}）");
        }
    }
}

/// 隔离执行体：actix 测试服务的 future 非 `Send`（`App` 内含 `Rc`），因此不做
/// `spawn`——用 [`CleanupGuard`] 覆盖成功与 panic 两条路径的数据自清。
async fn isolated<F, Fut>(salt: i64, body: F)
where
    F: FnOnce(PgPool, RunIds) -> Fut,
    Fut: Future<Output = ()>,
{
    let pool = connect_test_db().await;
    let ids = RunIds::new(salt);
    let mut guard = CleanupGuard::arm(&pool, ids).await;
    body(pool, ids).await;
    guard.finish().await;
}

// ── 夹具写入（真实物理表；软删用 `deleted_at` 表达） ─────────────────────────

async fn insert_scalar_date(pool: &PgPool, id: i64, mark: i64) {
    let mark_text = mark.to_string();
    let date_text = format!(
        "{}-{}-{}T00:00:00Z",
        &mark_text[0..4],
        &mark_text[4..6],
        &mark_text[6..8]
    );
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_scal-date"
               (id, mark, date, created_at, updated_at, created_by_id)
           VALUES ($1, $2::bigint::numeric, $3::text::timestamptz, NOW(), NOW(), $4)"#,
    )
    .bind(id)
    .bind(mark)
    .bind(&date_text)
    .bind(AUDIT_USER_ID)
    .execute(pool)
    .await
    .expect("插入 forecast 标量日期夹具");
}

async fn insert_scenario(pool: &PgPool, id: i64, code: &str, notice: &str, deadline: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_plan-mili-scenario"
               (id, code, notice, "qk_date-segm", created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'WF' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FMA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '!.BA' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(code)
    .bind(notice)
    .bind(deadline)
    .bind(AUDIT_USER_ID)
    .execute(pool)
    .await
    .expect("插入 forecast scenario 夹具");
}

async fn insert_event(pool: &PgPool, id: i64, date: Option<i64>, deleted: bool) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, qk_date, deleted_at, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, CASE WHEN $5 THEN now() ELSE NULL END, $6,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M39-EV-{id}"))
    .bind(format!("M39 事件 {id}"))
    .bind(date)
    .bind(deleted)
    .bind(AUDIT_USER_ID)
    .execute(pool)
    .await
    .expect("插入 forecast event 夹具");
}

async fn insert_link(
    pool: &PgPool,
    id: i64,
    scenario: i64,
    event: i64,
    period: Option<i64>,
    deleted: bool,
) {
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_plan_rr_event
               (id, code, notice, ref_left, ref_right, qk_period, deleted_at, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, CASE WHEN $7 THEN now() ELSE NULL END, $8)"#,
    )
    .bind(id)
    .bind(format!("M39-LN-{id}"))
    .bind(format!("M39 预测链接 {id}"))
    .bind(scenario)
    .bind(event)
    .bind(period)
    .bind(deleted)
    .bind(AUDIT_USER_ID)
    .execute(pool)
    .await
    .expect("插入 forecast link 夹具");
}

async fn insert_reason(pool: &PgPool, id: i64, left: i64, right: i64, deleted: bool) {
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_event_rr_reason
               (id, code, notice, ref_left, ref_right, qk_period, deleted_at, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, CASE WHEN $7 THEN now() ELSE NULL END, $8)"#,
    )
    .bind(id)
    .bind(format!("M39-CL-{id}"))
    .bind(format!("M39 因果链 {id}"))
    .bind(left)
    .bind(right)
    .bind(0_i64)
    .bind(deleted)
    .bind(AUDIT_USER_ID)
    .execute(pool)
    .await
    .expect("插入 causal link 夹具");
}

/// 2.1 装配夹具：dated / undated / 软删事件 / 重复 link / 缺失事件端 / 软删 link / 多条因果行。
async fn seed_projection_fixture(pool: &PgPool, ids: &RunIds) {
    let code = format!("M39-ACC-{}", ids.scenario);
    let name = format!("M39 精度装配 {}", ids.scenario);
    for (date_id, mark) in [
        (ids.date_before, MARK_BEFORE),
        (ids.deadline, MARK_DEADLINE),
        (ids.date_after, MARK_AFTER),
        (ids.date_soft, MARK_DEADLINE),
        (ids.date_other, MARK_OTHER),
    ] {
        insert_scalar_date(pool, date_id, mark).await;
    }
    insert_scenario(pool, ids.scenario, &code, &name, ids.deadline).await;
    insert_event(pool, ids.e0, Some(ids.date_before), false).await;
    insert_event(pool, ids.e1, Some(ids.date_after), false).await;
    insert_event(pool, ids.e2, None, false).await;
    insert_event(pool, ids.e3, Some(ids.date_soft), true).await;
    insert_event(pool, ids.e4, Some(ids.date_other), false).await;
    insert_link(pool, ids.l0, ids.scenario, ids.e0, Some(0), false).await;
    // 同一事件第二条 link：同 (ref_left, ref_right) 靠 qk_period 区分 ⇒ multiplicity 保留。
    insert_link(pool, ids.l1, ids.scenario, ids.e0, Some(1), false).await;
    insert_link(pool, ids.l2, ids.scenario, ids.e1, Some(0), false).await;
    insert_link(pool, ids.l3, ids.scenario, ids.e2, Some(0), false).await;
    // 软删事件：JOIN 端过滤，不进 projection。
    insert_link(pool, ids.l4, ids.scenario, ids.e3, Some(0), false).await;
    // 事件端缺失：JOIN 不产出。
    insert_link(
        pool,
        ids.l5,
        ids.scenario,
        ids.missing_event,
        Some(0),
        false,
    )
    .await;
    // 软删 link：本身不进 projection。
    insert_link(pool, ids.l6, ids.scenario, ids.e1, Some(2), true).await;

    insert_reason(pool, ids.r0, ids.e0, ids.e4, false).await;
    insert_reason(pool, ids.r1, ids.e1, ids.e2, false).await;
    insert_reason(pool, ids.r2, ids.e4, ids.e0, false).await;
    // 两端都不在链接触达事件集 ⇒ 不计。
    insert_reason(pool, ids.r3, ids.e4, ids.e4, false).await;
    // 软删因果行 ⇒ 不计。
    insert_reason(pool, ids.r4, ids.e0, ids.e1, true).await;
}

/// 2.2 可见性夹具：3 个链接触达事件（2 dated + 1 undated）与各 1 条因果行。
async fn seed_visibility_fixture(pool: &PgPool, ids: &RunIds) {
    let code = format!("M39-ACC-{}", ids.scenario);
    let name = format!("M39 精度装配 {}", ids.scenario);
    for (date_id, mark) in [
        (ids.date_before, MARK_BEFORE),
        (ids.deadline, MARK_DEADLINE),
        (ids.date_after, MARK_AFTER),
    ] {
        insert_scalar_date(pool, date_id, mark).await;
    }
    insert_scenario(pool, ids.scenario, &code, &name, ids.deadline).await;
    insert_event(pool, ids.e0, Some(ids.date_before), false).await;
    insert_event(pool, ids.e1, Some(ids.date_after), false).await;
    // 悬空标量日期引用（行不存在）⇒ 日期真值 None，计 undated。
    insert_event(pool, ids.e2, Some(ids.date_other), false).await;
    insert_link(pool, ids.l0, ids.scenario, ids.e0, Some(0), false).await;
    insert_link(pool, ids.l1, ids.scenario, ids.e1, Some(0), false).await;
    insert_link(pool, ids.l2, ids.scenario, ids.e2, Some(0), false).await;
    insert_reason(pool, ids.r0, ids.e0, ids.e1, false).await;
    insert_reason(pool, ids.r1, ids.e1, ids.e2, false).await;
    insert_reason(pool, ids.r2, ids.e2, ids.e0, false).await;
}

// ── 注册路由调用 ────────────────────────────────────────────────────────────

/// 走真实注册面 `register_service_routes` 的 `GET /service/future-forecast/forecast-scenarios/{id}/accuracy`。
async fn call_accuracy_route(
    pool: &PgPool,
    ctx: Option<RequestContext>,
    scenario_id: i64,
) -> (u16, Value) {
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                if let Some(ctx) = ctx.clone() {
                    req.extensions_mut().insert(ctx);
                }
                srv.call(req)
            })
            .configure(alioth_service_future_forecast::register_service_routes),
    )
    .await;

    let req = test::TestRequest::get()
        .uri(&format!(
            "/service/future-forecast/forecast-scenarios/{scenario_id}/accuracy"
        ))
        .to_request();
    let resp = test::call_service(&app, req).await;
    let status = resp.status().as_u16();
    let body: Value = test::read_body_json(resp).await;
    (status, body)
}

fn json_u64(body: &Value, key: &str) -> u64 {
    body[key]
        .as_u64()
        .unwrap_or_else(|| panic!("JSON 字段 {key} MUST 为无符号整数：{body}"))
}

fn json_f64(body: &Value, key: &str) -> f64 {
    body[key]
        .as_f64()
        .unwrap_or_else(|| panic!("JSON 字段 {key} MUST 为数值：{body}"))
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// 2.1 同一 linked-event projection 同时驱动日期指标与 causal count
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[tokio::test]
async fn one_linked_projection_drives_dates_and_causal_count() {
    isolated(1, |pool, ids| async move {
        seed_projection_fixture(&pool, &ids).await;
        let code = format!("M39-ACC-{}", ids.scenario);
        let name = format!("M39 精度装配 {}", ids.scenario);

        // ① 单次取数的 projection：重复 link 保留，软删事件 / 软删 link / 缺失事件端被排除。
        let projection = forecast_linked_events(&pool, ids.scenario)
            .await
            .expect("读取链接触达事件投影");
        assert_eq!(
            projection,
            vec![
                (ids.e0, Some(MARK_BEFORE)),
                (ids.e0, Some(MARK_BEFORE)),
                (ids.e1, Some(MARK_AFTER)),
                (ids.e2, None),
            ],
            "projection MUST 保留重复 link 的 multiplicity，且不含软删事件/软删 link/缺失事件端"
        );

        let (projection_ids, projection_dates) =
            visible_event_inputs(projection.clone(), &RlsPredicate::Unrestricted);
        assert_eq!(
            projection_ids,
            vec![ids.e0, ids.e0, ids.e1, ids.e2],
            "可见性过滤后的 id 集是 causal count 的输入（同一 projection）"
        );
        assert_eq!(
            projection_dates,
            vec![Some(MARK_BEFORE), Some(MARK_BEFORE), Some(MARK_AFTER), None],
            "日期指标输入 = 同一 projection 的日期真值列"
        );

        // ② 纯日期指标由同一 projection 推出（characterization：实现已满足即 PASS）。
        let standards = forecast_standard_rows(&pool).await.expect("读取评级标准");
        let expected = compute_accuracy(
            ids.scenario,
            Some(code.clone()),
            Some(name.clone()),
            Some(ids.deadline),
            Some(MARK_DEADLINE),
            projection_dates,
            standards,
        );
        assert_eq!(expected.linked_events, 4, "2 条 e0 link + e1 + e2");
        assert_eq!(expected.undated_events, 1, "仅 e2 缺 qk_date");
        assert_eq!(
            expected.on_time_events, 2,
            "e0 日期早于截止（含重复 link 的两次）"
        );
        assert!(
            (expected.accuracy - 2.0 / 3.0).abs() < 1e-12,
            "2/3 dated 准时，实际 {}",
            expected.accuracy
        );

        // ③ 服务层 DTO 与同一 projection 逐字一致（日期指标）。
        let dto = scenario_accuracy(&pool, ids.scenario, &RlsPredicate::Unrestricted)
            .await
            .expect("scenario_accuracy 读径")
            .expect("scenario 存在 ⇒ Some(dto)");
        assert_eq!(dto.scenario_id, ids.scenario);
        assert_eq!(dto.code.as_deref(), Some(code.as_str()));
        assert_eq!(dto.name.as_deref(), Some(name.as_str()));
        assert_eq!(dto.deadline, Some(ids.deadline));
        assert_eq!(dto.linked_events, expected.linked_events);
        assert_eq!(dto.undated_events, expected.undated_events);
        assert_eq!(dto.on_time_events, expected.on_time_events);
        assert_eq!(dto.accuracy, expected.accuracy);
        assert_eq!(dto.grade, expected.grade);
        assert_eq!(dto.grade_standard_id, expected.grade_standard_id);

        // ④ causal count 复用同一 projection id 集：3 条有效因果行，不随 event 日期行倍增。
        let causal = causal_link_count_for_events(&pool, &projection_ids)
            .await
            .expect("按 projection id 集计 causal 行");
        assert_eq!(
            causal, 3,
            "r0/r1/r2 各命中一次；r3 两端不在集合、r4 软删 ⇒ 3"
        );
        assert_eq!(
            dto.causal_link_count, causal,
            "DTO causalLinkCount MUST 与同一 projection 的独立计数一致"
        );
        assert_ne!(
            dto.causal_link_count,
            (projection_ids.len() as i64) * causal,
            "causal 行不得与 event 日期行做笛卡尔倍增（4 × 3 = 12）"
        );
    })
    .await;
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// 2.2 scenario_accuracy 三态可见性与未知 scenario
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[tokio::test]
async fn service_missing_visibility_key_keeps_unrestricted_aggregates() {
    isolated(2, |pool, ids| async move {
        seed_visibility_fixture(&pool, &ids).await;
        let mut ctx = RequestContext::with_username(1, "m39@example.com", "m39");
        ctx.set_visible_resource_ids("exchange_places", vec![ids.e0]);
        let pred = predicate_for(Some(&ctx), TYPE_EXCHANGE_EVENTS);
        assert_eq!(
            pred,
            RlsPredicate::Unrestricted,
            "缺 exchange_events 键 = 无约束（逐类型独立）"
        );

        let dto = scenario_accuracy(&pool, ids.scenario, &pred)
            .await
            .expect("scenario_accuracy 读径")
            .expect("scenario 存在 ⇒ Some(dto)");
        assert_eq!(dto.deadline, Some(ids.deadline));
        assert_eq!(dto.linked_events, 3, "缺键 MUST 保留全量链接触达事件");
        assert_eq!(dto.undated_events, 1);
        assert_eq!(dto.on_time_events, 1);
        assert!((dto.accuracy - 0.5).abs() < 1e-12);
        assert_eq!(dto.causal_link_count, 3, "全量事件集对应 3 条因果行");
    })
    .await;
}

#[tokio::test]
async fn service_empty_visibility_returns_zero_aggregates() {
    isolated(3, |pool, ids| async move {
        seed_visibility_fixture(&pool, &ids).await;
        let mut ctx = RequestContext::with_username(1, "m39@example.com", "m39");
        ctx.set_visible_resource_ids(TYPE_EXCHANGE_EVENTS, Vec::new());
        let pred = predicate_for(Some(&ctx), TYPE_EXCHANGE_EVENTS);
        assert_eq!(pred, RlsPredicate::Empty, "显式空授权 = 恒零行");

        let dto = scenario_accuracy(&pool, ids.scenario, &pred)
            .await
            .expect("空集 MUST NOT 报错")
            .expect("scenario 存在 ⇒ Some(dto)（空集不改变 404 语义）");
        assert_eq!(dto.scenario_id, ids.scenario);
        assert_eq!(
            dto.deadline,
            Some(ids.deadline),
            "情景自身字段不随事件可见性变化"
        );
        assert_eq!(dto.linked_events, 0);
        assert_eq!(dto.undated_events, 0);
        assert_eq!(dto.on_time_events, 0);
        assert_eq!(dto.accuracy, 0.0);
        assert_eq!(
            dto.causal_link_count, 0,
            "零事件 ⇒ 因果计数 0（不得回落全量）"
        );
    })
    .await;
}

#[tokio::test]
async fn service_subset_visibility_restricts_aggregates_and_causal_count() {
    isolated(4, |pool, ids| async move {
        seed_visibility_fixture(&pool, &ids).await;
        let mut ctx = RequestContext::with_username(1, "m39@example.com", "m39");
        ctx.set_visible_resource_ids(TYPE_EXCHANGE_EVENTS, vec![ids.e1]);
        let pred = predicate_for(Some(&ctx), TYPE_EXCHANGE_EVENTS);
        assert_eq!(pred, RlsPredicate::In(vec![ids.e1]));

        let dto = scenario_accuracy(&pool, ids.scenario, &pred)
            .await
            .expect("scenario_accuracy 读径")
            .expect("scenario 存在 ⇒ Some(dto)");
        assert_eq!(dto.linked_events, 1, "仅可见的 e1（150 晚于截止 100）");
        assert_eq!(dto.undated_events, 0);
        assert_eq!(dto.on_time_events, 0);
        assert_eq!(dto.accuracy, 0.0);
        assert_eq!(
            dto.causal_link_count, 2,
            "仅 r0/r1 命中 e1；r2 不含可见事件 ⇒ 2（非全量 3，也非 1 条日期行的倍增）"
        );
    })
    .await;
}

#[tokio::test]
async fn service_unknown_scenario_returns_none() {
    isolated(5, |pool, ids| async move {
        // 未插入的 scenario id 在库中确实不存在。
        let existing: i64 =
            sqlx::query_scalar(r#"SELECT COUNT(*) FROM isahl.zc_id_plan WHERE id = $1"#)
                .bind(ids.absent_scenario)
                .fetch_one(&pool)
                .await
                .expect("探查情景行");
        assert_eq!(existing, 0, "absent_scenario 必须为空");

        let dto = scenario_accuracy(&pool, ids.absent_scenario, &RlsPredicate::Unrestricted)
            .await
            .expect("未知 scenario MUST NOT 报数据库错误");
        assert!(
            dto.is_none(),
            "未知 scenario MUST 返回 None（由 handler 映射 404），MUST NOT 返回零值 DTO"
        );
    })
    .await;
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// 2.2 注册路由 `/forecast-scenarios/{id}/accuracy` 三态与 404
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[tokio::test]
async fn route_missing_visibility_key_returns_full_aggregates() {
    isolated(6, |pool, ids| async move {
        seed_visibility_fixture(&pool, &ids).await;
        let mut ctx = RequestContext::with_username(1, "m39@example.com", "m39");
        ctx.set_visible_resource_ids("exchange_places", vec![ids.e0]);

        let (status, body) = call_accuracy_route(&pool, Some(ctx), ids.scenario).await;
        assert_eq!(status, 200, "缺 exchange_events 键 ⇒ 全量：{body}");
        let scenario_text = ids.scenario.to_string();
        assert_eq!(body["scenarioId"].as_str(), Some(scenario_text.as_str()));
        // 截止是 `zc_id_scal-date` 行 id：id 语义 MUST 字符串承载（禁裸数值出 wire）。
        assert_eq!(
            body["deadline"]
                .as_str()
                .and_then(|deadline| deadline.parse::<i64>().ok()),
            Some(ids.deadline),
            "{body}"
        );
        assert_eq!(json_u64(&body, "linkedEvents"), 3);
        assert_eq!(json_u64(&body, "undatedEvents"), 1);
        assert_eq!(json_u64(&body, "onTimeEvents"), 1);
        assert!((json_f64(&body, "accuracy") - 0.5).abs() < 1e-12);
        assert_eq!(body["causalLinkCount"].as_i64(), Some(3));
    })
    .await;
}

#[tokio::test]
async fn route_empty_visibility_returns_200_with_zero_aggregates() {
    isolated(7, |pool, ids| async move {
        seed_visibility_fixture(&pool, &ids).await;
        let mut ctx = RequestContext::with_username(1, "m39@example.com", "m39");
        ctx.set_visible_resource_ids(TYPE_EXCHANGE_EVENTS, Vec::new());

        let (status, body) = call_accuracy_route(&pool, Some(ctx), ids.scenario).await;
        assert_eq!(
            status, 200,
            "空可见集 ⇒ 200 全零聚合（不是 404 / 也不是 500）：{body}"
        );
        let scenario_text = ids.scenario.to_string();
        assert_eq!(body["scenarioId"].as_str(), Some(scenario_text.as_str()));
        assert_eq!(json_u64(&body, "linkedEvents"), 0);
        assert_eq!(json_u64(&body, "undatedEvents"), 0);
        assert_eq!(json_u64(&body, "onTimeEvents"), 0);
        assert_eq!(json_f64(&body, "accuracy"), 0.0);
        assert_eq!(body["causalLinkCount"].as_i64(), Some(0));
    })
    .await;
}

#[tokio::test]
async fn route_subset_visibility_returns_subset_aggregates() {
    isolated(8, |pool, ids| async move {
        seed_visibility_fixture(&pool, &ids).await;
        let mut ctx = RequestContext::with_username(1, "m39@example.com", "m39");
        ctx.set_visible_resource_ids(TYPE_EXCHANGE_EVENTS, vec![ids.e1]);

        let (status, body) = call_accuracy_route(&pool, Some(ctx), ids.scenario).await;
        assert_eq!(status, 200, "子集可见 ⇒ 200 子集值：{body}");
        assert_eq!(json_u64(&body, "linkedEvents"), 1);
        assert_eq!(json_u64(&body, "undatedEvents"), 0);
        assert_eq!(json_u64(&body, "onTimeEvents"), 0);
        assert_eq!(json_f64(&body, "accuracy"), 0.0);
        assert_eq!(
            body["causalLinkCount"].as_i64(),
            Some(2),
            "子集因果计数 MUST 只覆盖可见事件"
        );
    })
    .await;
}

#[tokio::test]
async fn route_unknown_scenario_returns_404() {
    isolated(9, |pool, ids| async move {
        let (status, body) = call_accuracy_route(&pool, None, ids.absent_scenario).await;
        assert_eq!(
            status, 404,
            "未知 scenario MUST 404 而非零值 accuracy DTO：{body}"
        );
        assert_eq!(body["code"].as_str(), Some("NOT_FOUND"));
        assert!(
            body.get("linkedEvents").is_none(),
            "404 响应 MUST NOT 携带零值 accuracy DTO 字段：{body}"
        );
        let message = body["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(&ids.absent_scenario.to_string()),
            "404 错误文本 SHOULD 定位缺失的 scenario id：{message}"
        );
    })
    .await;
}

// ── 写径契约：情景 deadline 写口 + 链接引用 fail-closed ───────────────────────

/// 写径用例的码前缀（仓储创建的行 id 由库生成，按码清理）。
const WRITE_PREFIX: &str = "M39-DFA-WRITE-";

async fn purge_write_rows(pool: &PgPool) {
    for sql in [
        r#"DELETE FROM isahl.zc_id_plan_rr_event WHERE code LIKE $1"#,
        r#"DELETE FROM isahl.zc_id_plan WHERE code LIKE $1"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql, format!("{WRITE_PREFIX}%"))
            .expect("清理写径夹具");
    }
}

/// 情景 `deadline`（`qk_date-segm`）必须有写口——否则经 API 建的情景精度恒零；
/// 预测链接两端必填且必须真实存在——不得静默落 NULL 引用行。
#[tokio::test]
async fn write_path_persists_deadline_and_rejects_dangling_links() {
    let pool = connect_test_db().await;
    purge_write_rows(&pool).await;
    let ids = RunIds::new(77);
    for (date_id, mark) in [
        (ids.deadline, MARK_DEADLINE),
        (ids.date_before, MARK_BEFORE),
        (ids.date_after, MARK_AFTER),
    ] {
        insert_scalar_date(&pool, date_id, mark).await;
    }
    insert_scenario(
        &pool,
        ids.scenario,
        &format!("M39-FIX-SCN-{}", ids.scenario),
        "写径链接锚点",
        ids.deadline,
    )
    .await;
    insert_event(&pool, ids.e0, Some(ids.date_before), false).await;
    insert_event(&pool, ids.e1, Some(ids.date_after), false).await;

    // 情景 deadline：创建可写、更新可改、更新省略时保留既有值。
    // wire 形态：`zc_id_scal-date` 行 id 按字符串承载（兼容数值形态读取）。
    let wire_scenario: CreateForecastScenarioRequest = serde_json::from_value(serde_json::json!({
        "code": "x",
        "deadline": ids.deadline.to_string(),
    }))
    .expect("情景写侧 wire 反序列化");
    assert_eq!(wire_scenario.deadline, Some(ids.deadline));
    let scenarios = ForecastScenarioRepository::from(pool.clone());
    let created = scenarios
        .create(
            CreateForecastScenarioRequest {
                code: Some(format!("{WRITE_PREFIX}SCN")),
                name: Some("写径情景".into()),
                deadline: Some(ids.deadline),
                ..Default::default()
            },
            AUDIT_USER_ID,
        )
        .await
        .expect("创建带截止的情景");
    assert_eq!(created.deadline, Some(ids.deadline));
    let updated = scenarios
        .update(
            created.id,
            UpdateForecastScenarioRequest {
                deadline: Some(ids.date_before),
                ..Default::default()
            },
            AUDIT_USER_ID,
        )
        .await
        .expect("更新截止")
        .expect("更新返回行");
    assert_eq!(updated.deadline, Some(ids.date_before));
    let kept = scenarios
        .update(
            created.id,
            UpdateForecastScenarioRequest {
                name: Some("只改名".into()),
                ..Default::default()
            },
            AUDIT_USER_ID,
        )
        .await
        .expect("只改名")
        .expect("更新返回行");
    assert_eq!(
        kept.deadline,
        Some(ids.date_before),
        "更新省略 deadline = 保留既有值"
    );

    // 链接两端：缺任一端或指向不存在的行 ⇒ 400（事务回滚，不落行）。
    let links = ForecastLinkRepository::from(pool.clone());
    let link_request = |plan_id: Option<i64>, event_id: Option<i64>| CreateForecastLinkRequest {
        code: Some(format!("{WRITE_PREFIX}LNK")),
        plan_id,
        event_id,
    };
    for (label, req) in [
        ("两端皆缺", link_request(None, None)),
        ("缺事件端", link_request(Some(ids.scenario), None)),
        ("缺情景端", link_request(None, Some(ids.e0))),
        (
            "事件端不存在",
            link_request(Some(ids.scenario), Some(ids.missing_event)),
        ),
    ] {
        let err = links.create(req, AUDIT_USER_ID).await.expect_err(label);
        assert!(
            matches!(err, AliothError::BadRequest(_)),
            "{label}: {err:?}"
        );
    }
    let link = links
        .create(
            link_request(Some(ids.scenario), Some(ids.e0)),
            AUDIT_USER_ID,
        )
        .await
        .expect("两端真实的链接落行");
    assert_eq!(
        (link.plan_id, link.event_id),
        (Some(ids.scenario), Some(ids.e0))
    );
    // 写侧 wire 与读侧实体同名（snake_case），camelCase 兼容。
    for wire in [
        serde_json::json!({
            "code": "x",
            "planId": ids.scenario.to_string(),
            "eventId": ids.e0.to_string(),
        }),
        serde_json::json!({
            "code": "x",
            "plan_id": ids.scenario.to_string(),
            "event_id": ids.e0.to_string(),
        }),
    ] {
        let req: CreateForecastLinkRequest =
            serde_json::from_value(wire.clone()).expect("链接写侧 wire 反序列化");
        assert_eq!(
            (req.plan_id, req.event_id),
            (Some(ids.scenario), Some(ids.e0)),
            "wire={wire}"
        );
    }
    // 更新：显式提供的一端必须真实存在；省略的一端保留既有引用。
    let err = links
        .update(
            link.id,
            UpdateForecastLinkRequest {
                event_id: Some(ids.missing_event),
                ..Default::default()
            },
            AUDIT_USER_ID,
        )
        .await
        .expect_err("更新到悬空事件");
    assert!(matches!(err, AliothError::BadRequest(_)), "{err:?}");
    let relinked = links
        .update(
            link.id,
            UpdateForecastLinkRequest {
                event_id: Some(ids.e1),
                ..Default::default()
            },
            AUDIT_USER_ID,
        )
        .await
        .expect("改接事件")
        .expect("更新返回行");
    assert_eq!(
        (relinked.plan_id, relinked.event_id),
        (Some(ids.scenario), Some(ids.e1))
    );

    purge_write_rows(&pool).await;
    cleanup(&pool, &ids).await.expect("清理本 run 数据");
}
