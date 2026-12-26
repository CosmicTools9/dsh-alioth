//! Timeline 行级可见性证据（change `fix-cta-architecture-deepening`，M39 Task 1.3）。
//!
//! 契约（`specs/cta-exchange-epignosys/spec.md` Requirement「Computation visibility is verified
//! through real read interfaces」）：时空序还原的场所锚行与事件行 MUST 在**装配之前**按
//! `exchange_places` / `exchange_events` 谓词过滤（SQL 下推）——不可见锚不出现、其事件不
//! 进画布、不可见事件不落 `places[*].events` 也不落 `unplaced`。
//!
//! 存量实现已下推谓词（`timeline_place_rows` / `timeline_event_rows`）⇒ 本文件为
//! characterization 证据（首次即 PASS 合规，禁止制造假红）。
//!
//! 夹具 run 级唯一（9.0e18 段 + 微秒熵），只清本 run；失败也清（`LocalSet` + `spawn_local`
//! 捕获 panic 后清理再重抛）。运行器纪律：`#[tokio::test]` + `actix_web::test` 工具。

use actix_web::dev::Service as _;
use actix_web::{test, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::future::Future;
use std::sync::atomic::{AtomicI64, Ordering};

const SEGMENT: i64 = 20_000;
static SEQ: AtomicI64 = AtomicI64::new(0);

/// run 级唯一 id 段基址（9.0e18：高于演示种子 2.53e18 与运行时雪花 id）。
fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    9_000_000_000_000_000_000 + micros * 100_000 + seq * SEGMENT
}

/// 本 run 作用域封装：连接测试库 → 跑用例 → **无论成败**清理本 run 行 → 重抛 panic。
///
/// 用例体含 `actix_web::test::init_service` 的 `!Send` future ⇒ 用 `LocalSet` +
/// `tokio::task::spawn_local` 承载（`tokio::spawn` 要求 `Send`）；JoinError 的
/// `is_panic`/`into_panic` 保留「先清理、再原样重抛」语义。
async fn run_isolated<F, Fut>(body: F)
where
    F: FnOnce(PgPool, i64) -> Fut + 'static,
    Fut: Future<Output = ()> + 'static,
{
    let pool = connect_test_db().await;
    let base = run_base();
    let body_pool = pool.clone();
    let local = tokio::task::LocalSet::new();
    let outcome = local
        .run_until(async move {
            tokio::task::spawn_local(async move { body(body_pool, base).await }).await
        })
        .await;
    purge_run(&pool, base).await;
    pool.close().await;
    if let Err(err) = outcome {
        if err.is_panic() {
            std::panic::resume_unwind(err.into_panic());
        }
    }
}

/// 只清本 run（`id ∈ [base, base + SEGMENT)`）；禁止 TRUNCATE。
async fn purge_run(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for sql in [
        // 叶表必须先清（DELETE 父表不级联到继承子表）
        r#"DELETE FROM isahl."zc_id_even-log" WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl."zc_id_even-issue" WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl.zc_id_event WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl."zc_id_place" WHERE id >= $1 AND id < $2"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql, base, hi)
            .expect("清理本 run 夹具 MUST 成功（失败即红，不得静默残留）");
    }
}

/// 请求上下文：`None` ⇒ 缺键（Unrestricted），`Some(vec![])` ⇒ Empty。
fn ctx_with(pairs: &[(&str, Option<Vec<i64>>)]) -> RequestContext {
    let mut ctx = RequestContext::with_username(1, "m39-spacetime@test.local", "m39-spacetime");
    for (resource_type, ids) in pairs {
        if let Some(ids) = ids {
            ctx.set_visible_resource_ids(*resource_type, ids.clone());
        }
    }
    ctx
}

macro_rules! get_json {
    ($pool:expr, $ctx:expr, $uri:expr) => {{
        let uri: &str = $uri;
        let ctx: RequestContext = $ctx;
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new($pool.clone()))
                .wrap_fn(move |req, srv| {
                    req.extensions_mut().insert(ctx.clone());
                    srv.call(req)
                })
                .configure(alioth_service_exchange_spacetime::register_service_routes),
        )
        .await;
        let resp = test::call_service(&app, test::TestRequest::get().uri(uri).to_request()).await;
        let status = resp.status();
        let body: Value = test::read_body_json(resp).await;
        assert!(status.is_success(), "GET {} → {}: {}", uri, status, body);
        body
    }};
}

async fn insert_place(pool: &PgPool, id: i64, notice: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stor-plc-area"
               (id, code, notice, created_by_id, updated_by_id, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'PFB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FH' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M39-TL-PLACE-{id}"))
    .bind(notice)
    .execute(pool)
    .await
    .expect("插入 zc_id_place 夹具");
}

/// 事件夹具：`date` 为 `qk_date` 引用 id（None ⇒ 无时间锚），`place` 为空间锚。
///
/// `dk_*` 坐标 = ExchangeEvent 声明面（TX/FHC/↓_EP，与真实写径对齐）：ALIOTH_ONTOLOGY_SPEC §6.12「声明即必须」。
async fn insert_event(pool: &PgPool, id: i64, notice: &str, date: Option<i64>, place: Option<i64>) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, qk_date, fk_place, timeline, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, $6, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M39-TL-EVT-{id}"))
    .bind(notice)
    .bind(date)
    .bind(place)
    .bind(serde_json::json!([{ "at": "2026-01-01T00:00:00Z", "step": 1 }]))
    .execute(pool)
    .await
    .expect("插入 zc_id_event 夹具");
}

const TIMELINE_URI: &str = "/service/exchange-spacetime/exchange-events/timeline";

fn place_ids(timeline: &Value) -> Vec<String> {
    timeline["places"]
        .as_array()
        .expect("places MUST 是数组")
        .iter()
        .filter_map(|place| place["placeId"].as_str().map(str::to_owned))
        .collect()
}

fn events_of_place(timeline: &Value, place: i64) -> Vec<String> {
    timeline["places"]
        .as_array()
        .expect("places MUST 是数组")
        .iter()
        .filter(|row| row["placeId"] == json!(place.to_string()))
        .flat_map(|row| row["events"].as_array().cloned().unwrap_or_default())
        .filter_map(|event| event["id"].as_str().map(str::to_owned))
        .collect()
}

fn unplaced_ids(timeline: &Value) -> Vec<String> {
    timeline["unplaced"]
        .as_array()
        .expect("unplaced MUST 是数组")
        .iter()
        .filter_map(|event| event["id"].as_str().map(str::to_owned))
        .collect()
}

/// 显式空授权 ⇒ 空画布（零场所零事件）。
#[tokio::test]
async fn timeline_empty_visibility_returns_empty_canvas() {
    run_isolated(|pool, base| async move {
        let (place, event) = (base + 1, base + 2);
        insert_place(&pool, place, "M39 空集场所").await;
        insert_event(&pool, event, "M39 空集事件", None, Some(place)).await;

        let timeline = get_json!(
            pool,
            ctx_with(&[
                ("exchange_places", Some(Vec::new())),
                ("exchange_events", Some(Vec::new())),
            ]),
            TIMELINE_URI
        );
        assert_eq!(timeline["places"], json!([]), "空 places 谓词 ⇒ 零锚");
        assert_eq!(timeline["unplaced"], json!([]), "空 events 谓词 ⇒ 零事件");
    })
    .await;
}

/// 子集：可见锚只挂可见事件；不可见锚的事件不入画布（装配前过滤）。
#[tokio::test]
async fn timeline_subset_filters_anchors_and_events_before_assembly() {
    run_isolated(|pool, base| async move {
        let (p1, p2) = (base + 1, base + 2);
        let (e1, e2, e3) = (base + 3, base + 4, base + 5);
        insert_place(&pool, p1, "M39 可见渠道").await;
        insert_place(&pool, p2, "M39 不可见渠道").await;
        insert_event(&pool, e1, "M39 可见锚事件", Some(100), Some(p1)).await;
        insert_event(&pool, e2, "M39 不可见锚事件", Some(101), Some(p2)).await;
        insert_event(&pool, e3, "M39 无锚事件", None, None).await;

        let timeline = get_json!(
            pool,
            ctx_with(&[
                ("exchange_places", Some(vec![p1])),
                ("exchange_events", Some(vec![e1, e2, e3])),
            ]),
            TIMELINE_URI
        );
        assert_eq!(
            place_ids(&timeline),
            vec![p1.to_string()],
            "子集可见性：只有可见场所锚入画"
        );
        assert_eq!(
            events_of_place(&timeline, p1),
            vec![e1.to_string()],
            "可见锚挂可见事件"
        );
        assert_eq!(
            unplaced_ids(&timeline),
            vec![e3.to_string()],
            "无锚可见事件落 unplaced"
        );
        let all_events: Vec<String> = place_ids(&timeline)
            .iter()
            .flat_map(|place| events_of_place(&timeline, place.parse().expect("placeId 数值")))
            .chain(unplaced_ids(&timeline))
            .collect();
        assert!(
            !all_events.contains(&e2.to_string()),
            "不可见场所锚的事件 MUST NOT 入画布：{all_events:?}"
        );

        // 场所可见但事件不可见 ⇒ 该锚仍在，事件为空。
        let hidden_event = get_json!(
            pool,
            ctx_with(&[
                ("exchange_places", Some(vec![p1, p2])),
                ("exchange_events", Some(vec![e1])),
            ]),
            TIMELINE_URI
        );
        assert_eq!(
            events_of_place(&hidden_event, p2),
            Vec::<String>::new(),
            "不可见事件 MUST NOT 落任何锚的事件集"
        );
        assert!(
            unplaced_ids(&hidden_event).is_empty(),
            "不可见 e3 不入 unplaced"
        );
    })
    .await;
}

/// 缺键 ⇒ Unrestricted：全量锚与事件（含 unplaced）。
#[tokio::test]
async fn timeline_missing_visibility_key_keeps_unrestricted_read() {
    run_isolated(|pool, base| async move {
        let (p1, p2) = (base + 1, base + 2);
        let (e1, e2, e3) = (base + 3, base + 4, base + 5);
        insert_place(&pool, p1, "M39 全量渠道一").await;
        insert_place(&pool, p2, "M39 全量渠道二").await;
        insert_event(&pool, e1, "M39 全量事件一", Some(200), Some(p1)).await;
        insert_event(&pool, e2, "M39 全量事件二", Some(201), Some(p2)).await;
        insert_event(&pool, e3, "M39 全量无锚事件", None, None).await;

        let timeline = get_json!(pool, ctx_with(&[]), TIMELINE_URI);
        let places = place_ids(&timeline);
        assert!(
            places.contains(&p1.to_string()) && places.contains(&p2.to_string()),
            "缺键 MUST 保留全量锚：{places:?}"
        );
        assert_eq!(events_of_place(&timeline, p1), vec![e1.to_string()]);
        assert_eq!(events_of_place(&timeline, p2), vec![e2.to_string()]);
        assert!(unplaced_ids(&timeline).contains(&e3.to_string()));
    })
    .await;
}

/// 混合行型夹具（共享继承族）：按真实载体形状插入非正式交易行。
///
/// - `source_row` / `candidate`：叶 `zc_id_even-log`，对象 timeline（原始行/候选载荷），坐标同写径；
/// - `archive_snapshot` / `restore_summary`：叶，`timeline.kind` 分类，坐标 `↓_EX`（归档运行面）；
/// - `risk_finding`：叶 `zc_id_even-issue`，数组 timeline 但坐标为空（风险发现自有载体）；
/// - `legacy_coords` / `legacy_shape`：父表行，分别以非 canonical 坐标 / 对象 timeline 违规。
async fn insert_mixed_event(pool: &PgPool, id: i64, kind: &str) {
    let (sql, timeline) = match kind {
        "source_row" => (
            r#"INSERT INTO isahl."zc_id_even-log"
                   (id, code, notice, timeline, created_by_id, updated_by_id,
                    dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, $4, 1, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
            json!({"file": format!("src-{id}")}),
        ),
        "candidate" => (
            r#"INSERT INTO isahl."zc_id_even-log"
                   (id, code, notice, timeline, created_by_id, updated_by_id,
                    dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, $4, 1, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
            json!({"candidate": format!("cand-{id}")}),
        ),
        "archive_snapshot" => (
            r#"INSERT INTO isahl."zc_id_even-log"
                   (id, code, notice, timeline, created_by_id, updated_by_id,
                    dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, $4, 1, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EX' AND deleted_at IS NULL))"#,
            json!({"kind": "archive-snapshot", "rows": []}),
        ),
        "restore_summary" => (
            r#"INSERT INTO isahl."zc_id_even-log"
                   (id, code, notice, timeline, created_by_id, updated_by_id,
                    dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, $4, 1, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EX' AND deleted_at IS NULL))"#,
            json!({"kind": "restore-summary", "restored": 1}),
        ),
        "risk_finding" => (
            r#"INSERT INTO isahl."zc_id_even-issue"
                   (id, code, notice, timeline, created_by_id, updated_by_id,
                    dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, $4, 1, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FF' AND deleted_at IS NULL))"#,
            json!([{"at": "2026-03-06T10:05:00+08:00", "step": 1}]),
        ),
        "legacy_coords" => (
            r#"INSERT INTO isahl."zc_id_even-log"
                   (id, code, notice, timeline, created_by_id, updated_by_id,
                    dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, $4, 1, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHB' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_GN' AND deleted_at IS NULL))"#,
            json!([{"at": "2026-03-06T10:05:00+08:00", "step": 1}]),
        ),
        "legacy_shape" => (
            r#"INSERT INTO isahl."zc_id_even-log"
                   (id, code, notice, timeline, created_by_id, updated_by_id,
                    dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, $4, 1, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
            json!({"payload": format!("legacy-{id}")}),
        ),
        other => panic!("未知混合行型 {other}"),
    };
    sqlx::query(sql)
        .bind(id)
        .bind(format!("M39-TL-MIX-{kind}-{id}"))
        .bind(format!("M39 混合行 {kind}"))
        .bind(timeline)
        .execute(pool)
        .await
        .expect("插入混合行夹具");
}

/// 混合行型：即使全部 id 都在可见集内，也只有 canonical facts 进入画布
/// （SOURCE_ROW/candidate/archive/restore/RiskFinding/旧坐标/旧形状一律不可见）。
#[tokio::test]
async fn timeline_mixed_row_types_keep_only_canonical_facts() {
    run_isolated(|pool, base| async move {
        let place = base + 1;
        let canonical = base + 2;
        let mixed = (
            base + 3,
            base + 4,
            base + 5,
            base + 6,
            base + 7,
            base + 8,
            base + 9,
        );
        insert_place(&pool, place, "M39 混合行渠道").await;
        insert_event(
            &pool,
            canonical,
            "M39 canonical 事实",
            Some(300),
            Some(place),
        )
        .await;
        for (id, kind) in [
            (mixed.0, "source_row"),
            (mixed.1, "candidate"),
            (mixed.2, "archive_snapshot"),
            (mixed.3, "restore_summary"),
            (mixed.4, "risk_finding"),
            (mixed.5, "legacy_coords"),
            (mixed.6, "legacy_shape"),
        ] {
            insert_mixed_event(&pool, id, kind).await;
        }

        let visible_events: Vec<i64> = vec![
            canonical, mixed.0, mixed.1, mixed.2, mixed.3, mixed.4, mixed.5, mixed.6,
        ];
        let timeline = get_json!(
            pool,
            ctx_with(&[
                ("exchange_places", Some(vec![place])),
                ("exchange_events", Some(visible_events)),
            ]),
            TIMELINE_URI
        );
        assert_eq!(
            events_of_place(&timeline, place),
            vec![canonical.to_string()],
            "混合行型 MUST 只保留 canonical fact：{timeline}"
        );
        assert!(
            unplaced_ids(&timeline).is_empty(),
            "混合行 MUST NOT 落 unplaced：{timeline}"
        );
    })
    .await;
}
