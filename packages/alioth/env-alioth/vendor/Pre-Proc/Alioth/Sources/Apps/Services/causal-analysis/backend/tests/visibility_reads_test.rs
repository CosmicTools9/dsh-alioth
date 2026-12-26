//! Graph / Derive 行级可见性证据（change `fix-cta-architecture-deepening`，M39 Task 1）。
//!
//! 契约（`specs/cta-exchange-epignosys/spec.md` Requirement「Computation visibility is verified
//! through real read interfaces」）：
//! - Graph 边过滤 MUST 在 SQL 内完成（`causal_link_rows(db, pred)`）：`Empty` 零行短路、
//!   `In` 走 `id = ANY`、`Unrestricted` 保持原查询——不可见边不装配、不评分、不贡献节点；
//! - enrich（event/place 贴标）同口径：不可见行无 label，退回 id；
//! - Q5：Graph 隐藏边，Derive 仍用**全库边**压制重复候选（排除「已存在」独立于查看者可见性）；
//! - Derive 事件集可见性在 LIMIT 之前下推：不可见事件不占限额、不参与评分、不计
//!   `skippedUndated`。
//!
//! 夹具 run 级唯一（9.0e18 段 + 微秒熵；高于演示种子 2.53e18 与运行时雪花 id），
//! 只清本 run 的 id 段；失败也清（`LocalSet` + `spawn_local` 捕获 panic 后清理再重抛）。
//!
//! 运行器纪律：`#[tokio::test]` + `actix_web::test` 工具（与仓内既有 backend tests 范式一致），
//! 显式 `RUST_TEST_THREADS=1` 与共享 DB 锁。
//! 目标用例的 RED→GREEN 判据：`causal_link_rows` 收 `RlsPredicate` 前，本文件对
//! `causal_link_rows(&closed_pool, &RlsPredicate::Empty)` 的断言无法编译（旧签名 1 参数），
//! 即「Empty 不触库」的 SQL 短路语义尚不存在；其余 Graph/Derive 用例是既有行为的
//! characterization（内存过滤已能通过，禁止制造假红）。

use actix_web::dev::Service as _;
use actix_web::{test, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use common::visibility::RlsPredicate;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::future::Future;
use std::sync::atomic::{AtomicI64, Ordering};

use alioth_service_causal_analysis::repositories::{causal_link_rows, derive_event_rows};

/// 每 run id 段大小（微秒熵 × 10 万 + 调用序号 × 2 万；段内 2 万个 id 容纳全部夹具）。
const SEGMENT: i64 = 20_000;
/// run 内调用序号（同文件多用例共享进程 ⇒ 序号保证段不重叠）。
static SEQ: AtomicI64 = AtomicI64::new(0);

/// run 级唯一 id 段基址。
///
/// 9.0e18 基址：高于演示种子（`seed-cta-demo-data.sql` 的 2.53e18）与运行时雪花 id
/// （`gen_next_zuid()` ≈ 1e14–2.3e15），故本 run 夹具恒为「最新」行，
/// 既证明可见性又在 `< i64::MAX`（9.223e18）安全区内。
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
/// `tokio::task::spawn_local` 承载（`tokio::spawn` 要求 `Send`，会把 `App` 的
/// `Extensions`（`Box<dyn Any>`）判为不可发送）。JoinError 保留 `is_panic`/`into_panic`
/// 语义 ⇒ 清理先执行、panic 原样重抛（失败报红且不残留夹具）。
///
/// 清理按 id 段（`[base, base + SEGMENT)`）删除，不触碰其他 run/演示数据；
/// 禁止 TRUNCATE。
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

/// 只清本 run（`id ∈ [base, base + SEGMENT)`）；表清单 = 本文件夹具写入面。
async fn purge_run(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for sql in [
        r#"DELETE FROM isahl.zc_id_event_rr_reason WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl.zc_id_operation_rr_event WHERE id >= $1 AND id < $2"#,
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
    let mut ctx = RequestContext::with_username(1, "m39-graph@test.local", "m39-graph");
    for (resource_type, ids) in pairs {
        if let Some(ids) = ids {
            ctx.set_visible_resource_ids(*resource_type, ids.clone());
        }
    }
    ctx
}

/// 注册路由 GET（真实 `App` + 真实 scope 装配，只注入 `RequestContext`）。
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
                .configure(alioth_service_causal_analysis::register_service_routes),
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
    .bind(format!("M39-VIS-PLACE-{id}"))
    .bind(notice)
    .execute(pool)
    .await
    .expect("插入 zc_id_place 夹具");
}

/// 事件夹具：合法 canonical 形状（数值 step、string label、RFC3339 at）；
/// `at` 为 None 的用例是**单独命名的 undated 场景**（数组条目缺 `at`，推导侧计入 `skippedUndated`）。
///
/// `dk_*` 坐标 = ExchangeEvent 声明面（TX/FHC/↓_EP，与真实写径对齐）：ALIOTH_ONTOLOGY_SPEC §6.12「声明即必须」。
async fn insert_event(pool: &PgPool, id: i64, notice: &str, place: Option<i64>, at: Option<&str>) {
    // canonical 事实 timeline MUST 是数组（父表谓词判据）：无时间锚 = 数组条目缺 `at`
    // （推导侧计入 `skippedUndated`），而不是 NULL/非数组载荷。
    let timeline = Some(match at {
        Some(at) => json!([{ "at": at, "step": 1, "label": "M39 可见性夹具" }]),
        None => json!([{ "step": 1, "label": "M39 无时间锚" }]),
    });
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, fk_place, timeline, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M39-VIS-EVT-{id}"))
    .bind(notice)
    .bind(place)
    .bind(timeline)
    .execute(pool)
    .await
    .expect("插入 zc_id_event 夹具");
}

/// 因果边夹具（`ref_left → ref_right`，`qk_period` = 周期权重）。
async fn insert_link(pool: &PgPool, id: i64, left: i64, right: i64, period: i64) {
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_event_rr_reason
               (id, code, notice, ref_left, ref_right, qk_period, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, 1, 1)"#,
    )
    .bind(id)
    .bind(format!("M39-VIS-LINK-{id}"))
    .bind(format!("M39 evidence link {id}"))
    .bind(left)
    .bind(right)
    .bind(period)
    .execute(pool)
    .await
    .expect("插入 zc_id_event_rr_reason 夹具");
}

/// 证据夹具（`ref_left` = 作业、`ref_right` = 事件 ⇒ 事件触达 +1）。
async fn insert_touch(pool: &PgPool, id: i64, operation: i64, event: i64) {
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_operation_rr_event
               (id, code, notice, ref_left, ref_right, qk_period, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, 1, 1)"#,
    )
    .bind(id)
    .bind(format!("M39-VIS-TOUCH-{id}"))
    .bind(format!("M39 touch {id}"))
    .bind(operation)
    .bind(event)
    .bind(202603_i64)
    .execute(pool)
    .await
    .expect("插入 zc_id_operation_rr_event 夹具");
}

fn graph_node(graph: &Value, id: i64) -> Option<&Value> {
    graph["nodes"]
        .as_array()?
        .iter()
        .find(|node| node["id"] == json!(id.to_string()))
}

fn graph_edges(graph: &Value) -> &Vec<Value> {
    graph["edges"].as_array().expect("edges MUST 是数组")
}

/// 候选对（限定在本 run id 域：库内其他数据不影响断言）。
fn candidate_pairs(dto: &Value, universe: &[i64]) -> Vec<(i64, i64)> {
    dto["candidates"]
        .as_array()
        .expect("candidates MUST 是数组")
        .iter()
        .filter_map(|candidate| {
            let source: i64 = candidate["source"].as_str()?.parse().ok()?;
            let target: i64 = candidate["target"].as_str()?.parse().ok()?;
            (universe.contains(&source) && universe.contains(&target)).then_some((source, target))
        })
        .collect()
}

const DERIVE_URI: &str =
    "/service/causal-analysis/causal-links/derive-candidates?min_confidence=0.1&limit=500";
const GRAPH_URI: &str = "/service/causal-analysis/causal-links/graph";

// ── Graph：empty / subset / unrestricted ─────────────────────────────────────

/// 显式空 `causal_links` ⇒ 空图（零边零节点），且 Empty 谓词在 SQL 层短路不触库。
#[tokio::test]
async fn graph_empty_visibility_returns_empty_graph_without_reading_links() {
    run_isolated(|pool, base| async move {
        let (place, e1, e2, link) = (base + 1, base + 2, base + 3, base + 4);
        insert_place(&pool, place, "M39 空集场所").await;
        insert_event(
            &pool,
            e1,
            "M39 空集事件一",
            Some(place),
            Some("2026-01-01T00:00:00Z"),
        )
        .await;
        insert_event(
            &pool,
            e2,
            "M39 空集事件二",
            Some(place),
            Some("2026-01-02T00:00:00Z"),
        )
        .await;
        insert_link(&pool, link, e1, e2, 80).await;

        let graph = get_json!(
            pool,
            ctx_with(&[
                ("causal_links", Some(Vec::new())),
                ("exchange_events", Some(vec![e1, e2])),
            ]),
            GRAPH_URI
        );
        assert_eq!(
            graph["edges"],
            json!([]),
            "显式空 causal_links MUST 返回零边（不得回落全量）"
        );
        assert_eq!(graph["nodes"], json!([]), "零边 ⇒ 零节点");

        // SQL 短路证据：Empty 谓词 MUST NOT 触库 ⇒ 已关闭的池仍应 Ok 零行。
        let closed = connect_test_db().await;
        closed.close().await;
        let rows = causal_link_rows(&closed, &RlsPredicate::Empty)
            .await
            .expect("Empty 谓词 MUST 短路返回零行（不得发起查询）");
        assert!(rows.is_empty(), "Empty 谓词恒零行");
    })
    .await;
}

/// 子集 `causal_links` ⇒ 只装配/评分可见边；不可见 enrichment 无 label。
#[tokio::test]
async fn graph_subset_filters_links_before_scoring_and_hides_invisible_enrichment() {
    run_isolated(|pool, base| async move {
        let (p1, p2) = (base + 1, base + 2);
        let (e1, e2, e3) = (base + 3, base + 4, base + 5);
        let (visible_link, hidden_link) = (base + 6, base + 7);
        let operation = base + 900;

        insert_place(&pool, p1, "M39 可见场所").await;
        insert_place(&pool, p2, "M39 不可见场所").await;
        insert_event(
            &pool,
            e1,
            "M39 可见事件",
            Some(p1),
            Some("2026-01-01T00:00:00Z"),
        )
        .await;
        insert_event(
            &pool,
            e2,
            "M39 不可见事件",
            Some(p2),
            Some("2026-01-02T00:00:00Z"),
        )
        .await;
        insert_event(
            &pool,
            e3,
            "M39 隐藏事件",
            None,
            Some("2026-01-03T00:00:00Z"),
        )
        .await;
        insert_link(&pool, visible_link, e1, e2, 86).await;
        insert_link(&pool, hidden_link, e2, e3, 60).await;
        // 两条触达（不同作业 ⇒ 满足 ref_left/ref_right/qk_period 唯一约束）⇒
        // e1 的 evidence_count = (2 + 0) / 2 = 1.0 ⇒ confidence = 0.86。
        insert_touch(&pool, base + 8, operation, e1).await;
        insert_touch(&pool, base + 9, operation + 1, e1).await;

        let graph = get_json!(
            pool,
            ctx_with(&[
                ("causal_links", Some(vec![visible_link])),
                ("exchange_events", Some(vec![e1])),
                ("exchange_places", Some(vec![p1])),
            ]),
            GRAPH_URI
        );

        let edges = graph_edges(&graph);
        assert_eq!(edges.len(), 1, "子集可见性 MUST 只装配可见边：{graph}");
        let edge = &edges[0];
        assert_eq!(edge["linkId"], json!(visible_link.to_string()));
        assert_eq!(edge["source"], json!(e1.to_string()));
        assert_eq!(edge["target"], json!(e2.to_string()));
        assert_eq!(edge["period"], json!(86));
        assert_eq!(edge["evidenceCount"], json!(1.0));
        let confidence = edge["confidence"].as_f64().expect("confidence 是数值");
        assert!(
            (confidence - 0.86).abs() < 1e-9,
            "可见边置信度 MUST 在该边上计算（0.86），实际 {confidence}"
        );

        // 不可见边不贡献节点 ⇒ 评分未处理隐藏 link。
        assert!(
            graph_node(&graph, e3).is_none(),
            "不可见边的端点 e3 MUST NOT 进入节点集：{graph}"
        );
        assert_eq!(graph["nodes"].as_array().expect("nodes").len(), 2);

        let visible_node = graph_node(&graph, e1).expect("e1 节点存在");
        assert_eq!(visible_node["label"], json!("M39 可见事件"));
        assert_eq!(visible_node["placeId"], json!(p1.to_string()));
        assert_eq!(visible_node["placeLabel"], json!("M39 可见场所"));

        // Q4：不可见事件无 label（节点因可见边仍在），不可见场所无 placeId/placeLabel。
        let hidden_node = graph_node(&graph, e2).expect("e2 节点由可见边引入");
        assert_eq!(
            hidden_node["label"],
            Value::Null,
            "不可见事件 MUST 无 label"
        );
        assert!(
            hidden_node.get("placeId").is_none(),
            "不可见场所 MUST 无 placeId：{hidden_node}"
        );
        assert!(
            hidden_node.get("placeLabel").is_none(),
            "不可见场所 MUST 无 placeLabel：{hidden_node}"
        );
    })
    .await;
}

/// 缺键 ⇒ Unrestricted：全量边与全量 enrichment。
#[tokio::test]
async fn graph_missing_visibility_key_keeps_unrestricted_read() {
    run_isolated(|pool, base| async move {
        let (place, e1, e2, e3) = (base + 1, base + 2, base + 3, base + 4);
        let (link_a, link_b) = (base + 5, base + 6);
        insert_place(&pool, place, "M39 全量场所").await;
        insert_event(
            &pool,
            e1,
            "M39 全量事件一",
            Some(place),
            Some("2026-01-01T00:00:00Z"),
        )
        .await;
        insert_event(
            &pool,
            e2,
            "M39 全量事件二",
            None,
            Some("2026-01-02T00:00:00Z"),
        )
        .await;
        insert_event(
            &pool,
            e3,
            "M39 全量事件三",
            Some(place),
            Some("2026-01-03T00:00:00Z"),
        )
        .await;
        insert_link(&pool, link_a, e1, e2, 50).await;
        insert_link(&pool, link_b, e2, e3, 60).await;

        let graph = get_json!(pool, ctx_with(&[]), GRAPH_URI);
        let link_ids: Vec<String> = graph_edges(&graph)
            .iter()
            .filter_map(|edge| edge["linkId"].as_str().map(str::to_owned))
            .collect();
        assert!(
            link_ids.contains(&link_a.to_string()) && link_ids.contains(&link_b.to_string()),
            "缺键 MUST 保留全量边：{link_ids:?}"
        );

        let node = graph_node(&graph, e1).expect("e1 在全量图中");
        assert_eq!(node["label"], json!("M39 全量事件一"));
        assert_eq!(node["placeLabel"], json!("M39 全量场所"));
    })
    .await;
}

// ── Q5：Graph 隐藏边，Derive 仍以全库边压制 ────────────────────────────────

#[tokio::test]
async fn suppression_keeps_q5_semantics_for_invisible_existing_edges() {
    run_isolated(|pool, base| async move {
        let (e1, e2, e3) = (base + 1, base + 2, base + 3);
        let hidden_link = base + 4;
        // 纯时序链：e1 < e2 < e3（无场所 ⇒ 同地分支不计，min_confidence=0.1 只保留 0.4 方向）。
        insert_event(
            &pool,
            e1,
            "M39 Q5 事件一",
            None,
            Some("2026-01-01T00:00:00Z"),
        )
        .await;
        insert_event(
            &pool,
            e2,
            "M39 Q5 事件二",
            None,
            Some("2026-01-02T00:00:00Z"),
        )
        .await;
        insert_event(
            &pool,
            e3,
            "M39 Q5 事件三",
            None,
            Some("2026-01-03T00:00:00Z"),
        )
        .await;
        insert_link(&pool, hidden_link, e1, e2, 70).await;

        let ctx = || {
            ctx_with(&[
                ("causal_links", Some(Vec::new())),
                ("exchange_events", Some(vec![e1, e2, e3])),
            ])
        };

        let graph = get_json!(pool, ctx(), GRAPH_URI);
        assert_eq!(
            graph["edges"],
            json!([]),
            "Q6：不可见边 MUST NOT 出现在图中"
        );

        let derive = get_json!(pool, ctx(), DERIVE_URI);
        assert_eq!(derive["eventCount"], json!(3), "可见事件全部参与推导");
        assert_eq!(derive["skippedUndated"], json!(0), "本 run 事件均有时间戳");
        let pairs = candidate_pairs(&derive, &[e1, e2, e3]);
        assert!(
            !pairs.contains(&(e1, e2)),
            "Q5：不可见既有边 MUST 仍压制 (e1, e2)，实际 {pairs:?}"
        );
        assert!(
            pairs.contains(&(e1, e3)) && pairs.contains(&(e2, e3)),
            "非既有边 MUST 仍产生候选，实际 {pairs:?}"
        );
    })
    .await;
}

// ── Derive：empty / subset / unrestricted / pre-LIMIT ───────────────────────

#[tokio::test]
async fn derive_empty_visibility_yields_empty_derivation() {
    run_isolated(|pool, base| async move {
        let (e1, e2) = (base + 1, base + 2);
        insert_event(
            &pool,
            e1,
            "M39 空集推导事件一",
            None,
            Some("2026-01-01T00:00:00Z"),
        )
        .await;
        insert_event(
            &pool,
            e2,
            "M39 空集推导事件二",
            None,
            Some("2026-01-02T00:00:00Z"),
        )
        .await;
        insert_link(&pool, base + 3, e1, e2, 60).await;

        let derive = get_json!(
            pool,
            ctx_with(&[("exchange_events", Some(Vec::new()))]),
            DERIVE_URI
        );
        assert_eq!(derive["eventCount"], json!(0), "显式空可见集 ⇒ 零事件");
        assert_eq!(derive["skippedUndated"], json!(0), "不可见事件不计数");
        assert_eq!(derive["candidates"], json!([]), "零事件 ⇒ 零候选");
        assert_eq!(derive["nodes"], json!([]), "零候选 ⇒ 零节点");
    })
    .await;
}

#[tokio::test]
async fn derive_subset_filters_before_scoring_and_undated_counts() {
    run_isolated(|pool, base| async move {
        let (p1, e1, e2, undated_visible, undated_hidden, dated_hidden) =
            (base + 1, base + 2, base + 3, base + 4, base + 5, base + 6);
        insert_place(&pool, p1, "M39 推导可见场所").await;
        insert_event(
            &pool,
            e1,
            "M39 推导可见事件一",
            Some(p1),
            Some("2026-01-01T00:00:00Z"),
        )
        .await;
        insert_event(
            &pool,
            e2,
            "M39 推导可见事件二",
            None,
            Some("2026-01-02T00:00:00Z"),
        )
        .await;
        insert_event(&pool, undated_visible, "M39 推导无时间可见", None, None).await;
        insert_event(&pool, undated_hidden, "M39 推导无时间不可见", None, None).await;
        insert_event(
            &pool,
            dated_hidden,
            "M39 推导有日期不可见",
            None,
            Some("2026-01-09T00:00:00Z"),
        )
        .await;

        let universe = [e1, e2, undated_visible, undated_hidden, dated_hidden];
        let subset_ctx = || {
            ctx_with(&[
                ("exchange_events", Some(vec![e1, e2, undated_visible])),
                ("exchange_places", Some(vec![p1])),
            ])
        };

        let derive = get_json!(pool, subset_ctx(), DERIVE_URI);
        assert_eq!(derive["eventCount"], json!(3), "子集可见集只含 3 个事件");
        assert_eq!(
            derive["skippedUndated"],
            json!(1),
            "只有可见的无时间事件计入 skippedUndated（不可见不计数）"
        );
        let pairs = candidate_pairs(&derive, &universe);
        assert_eq!(
            pairs,
            vec![(e1, e2)],
            "子集可见性：仅可见事件评分（不可见事件不参与）"
        );

        // enrichment 同口径：可见事件带 label/placeLabel，不可见事件无节点。
        let nodes = derive["nodes"].as_array().expect("nodes");
        let node_ids: Vec<String> = nodes
            .iter()
            .filter_map(|node| node["id"].as_str().map(str::to_owned))
            .collect();
        assert!(node_ids.contains(&e1.to_string()));
        assert!(!node_ids.contains(&undated_hidden.to_string()));
        assert!(!node_ids.contains(&dated_hidden.to_string()));
        let node = nodes
            .iter()
            .find(|node| node["id"] == json!(e1.to_string()))
            .expect("e1 候选节点");
        assert_eq!(node["label"], json!("M39 推导可见事件一"));
        assert_eq!(node["placeLabel"], json!("M39 推导可见场所"));

        // 缺键 ⇒ Unrestricted：不可见事件恢复参与推导。
        let unrestricted = get_json!(pool, ctx_with(&[]), DERIVE_URI);
        let event_count = unrestricted["eventCount"]
            .as_u64()
            .expect("eventCount 是整数");
        assert!(
            event_count >= 5,
            "Unrestricted MUST 覆盖本 run 全部事件：{event_count}"
        );
        let unrestricted_pairs = candidate_pairs(&unrestricted, &universe);
        assert!(
            unrestricted_pairs.contains(&(e1, dated_hidden)),
            "Unrestricted 下不可见事件 MUST 参与候选：{unrestricted_pairs:?}"
        );
    })
    .await;
}

/// 可见性 MUST 在 SQL LIMIT 之前下推：不可见（更新）事件不占限额。
///
/// 仓内 layer 断言（真实 DB、真实 SQL）：直接调用带谓词的读行函数，
/// 用「3 个可见旧 id + 5 个不可见新 id」验证 `In` 限额后仍返回全部可见行，
/// `Empty` 零行，`Unrestricted` 的最新窗口被不可见行占满。
#[tokio::test]
async fn derive_event_rows_applies_visibility_before_limit() {
    run_isolated(|pool, base| async move {
        for offset in 1..=3 {
            let id = base + offset;
            insert_event(
                &pool,
                id,
                "M39 pre-limit 可见",
                None,
                Some("2026-02-01T00:00:00Z"),
            )
            .await;
        }
        for offset in 5..=9 {
            let id = base + offset;
            insert_event(
                &pool,
                id,
                "M39 pre-limit 不可见",
                None,
                Some("2026-02-02T00:00:00Z"),
            )
            .await;
        }
        let visible: Vec<i64> = (1..=3).map(|offset| base + offset).collect();

        let subset = derive_event_rows(
            &pool,
            3,
            &RlsPredicate::In(visible.clone()),
            &RlsPredicate::Empty,
        )
        .await
        .expect("In 谓词读事件行");
        let mut subset_ids: Vec<i64> = subset.iter().map(|row| row.0).collect();
        subset_ids.sort_unstable();
        assert_eq!(
            subset_ids, visible,
            "In 谓词 MUST 在 LIMIT 前过滤：不可见的新行不得吃掉限额"
        );

        let empty = derive_event_rows(&pool, 3, &RlsPredicate::Empty, &RlsPredicate::Empty)
            .await
            .expect("Empty 谓词读事件行");
        assert!(empty.is_empty(), "Empty 谓词恒零行");

        let unrestricted =
            derive_event_rows(&pool, 3, &RlsPredicate::Unrestricted, &RlsPredicate::Empty)
                .await
                .expect("Unrestricted 读事件行");
        assert_eq!(unrestricted.len(), 3, "Unrestricted 保持原 LIMIT 查询");
        let unrestricted_ids: Vec<i64> = unrestricted.iter().map(|row| row.0).collect();
        assert!(
            unrestricted_ids.iter().all(|id| !visible.contains(id)),
            "不可见新行占满 LIMIT 窗口（正是 SQL 下推要解决的形态）：{unrestricted_ids:?}"
        );
    })
    .await;
}

/// DTO JSON keyset 契约：所有对象键 MUST camelCase（出现 `_` 即 wire 泄漏）。
fn assert_camel_case_keys(value: &Value) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                assert!(
                    !key.contains('_'),
                    "DTO key MUST camelCase（含下划线即泄漏）：`{key}` in {value}"
                );
                assert_camel_case_keys(child);
            }
        }
        Value::Array(items) => items.iter().for_each(assert_camel_case_keys),
        _ => {}
    }
}

/// 列表 DTO keyset：`causal-links` 行对象键全 camelCase（`causeEventId/effectEventId`）。
#[tokio::test]
async fn causal_link_list_dto_keyset_is_camel_case() {
    run_isolated(|pool, base| async move {
        let link = base + 101;
        let cause = base + 102;
        let effect = base + 103;
        insert_link(&pool, link, cause, effect, 202603).await;

        let body = get_json!(
            &pool,
            ctx_with(&[]),
            &format!("/service/causal-analysis/causal-links?search=M39-VIS-LINK-{link}")
        );
        assert_camel_case_keys(&body["data"]["items"]);
        let row = body["data"]["items"]
            .as_array()
            .expect("列表信封 items")
            .iter()
            .find(|row| row["id"] == json!(link.to_string()))
            .expect("本 run 因果边行");
        assert_eq!(row["causeEventId"], json!(cause.to_string()), "{row}");
        assert_eq!(row["effectEventId"], json!(effect.to_string()), "{row}");
        assert!(
            row.get("cause_event_id").is_none() && row.get("effect_event_id").is_none(),
            "snake_case 键 MUST 不出现：{row}"
        );
    })
    .await;
}

/// 混合行夹具（共享继承族）：非正式交易行的真实载体形状。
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
            json!([{"at": "2026-01-05T00:00:00Z", "step": 1}]),
        ),
        "legacy_coords" => (
            r#"INSERT INTO isahl."zc_id_even-log"
                   (id, code, notice, timeline, created_by_id, updated_by_id,
                    dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, $4, 1, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHB' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_GN' AND deleted_at IS NULL))"#,
            json!([{"at": "2026-01-06T00:00:00Z", "step": 1}]),
        ),
        other => panic!("未知混合行型 {other}"),
    };
    sqlx::query(sql)
        .bind(id)
        .bind(format!("M39-MIX-{kind}-{id}"))
        .bind(format!("M39 混合行 {kind}"))
        .bind(timeline)
        .execute(pool)
        .await
        .expect("插入混合行夹具");
}

/// 混合行型：derive 只以 canonical facts 推导；graph enrich 对非 canonical 端点无 label。
#[tokio::test]
async fn mixed_row_types_are_absent_from_derive_and_enrichment() {
    run_isolated(|pool, base| async move {
        let place = base + 1;
        let (e1, e2) = (base + 2, base + 3);
        let mixed = (base + 4, base + 5, base + 6, base + 7, base + 8, base + 9);
        let mixed_ids = [mixed.0, mixed.1, mixed.2, mixed.3, mixed.4, mixed.5];
        let link = base + 10;
        insert_place(&pool, place, "M39 混合行场所").await;
        insert_event(
            &pool,
            e1,
            "M39 canonical 事实一",
            Some(place),
            Some("2026-01-01T00:00:00Z"),
        )
        .await;
        insert_event(
            &pool,
            e2,
            "M39 canonical 事实二",
            Some(place),
            Some("2026-01-02T00:00:00Z"),
        )
        .await;
        for (id, kind) in [
            (mixed.0, "source_row"),
            (mixed.1, "candidate"),
            (mixed.2, "archive_snapshot"),
            (mixed.3, "restore_summary"),
            (mixed.4, "risk_finding"),
            (mixed.5, "legacy_coords"),
        ] {
            insert_mixed_event(&pool, id, kind).await;
        }
        // 可见边连到非 canonical 端点：边本身可见，enrich 必须无 label。
        insert_link(&pool, link, e1, mixed.0, 70).await;

        let universe: Vec<i64> = vec![e1, e2, mixed.0, mixed.1, mixed.2, mixed.3, mixed.4, mixed.5];
        let derive = get_json!(
            pool,
            ctx_with(&[("exchange_events", Some(universe.clone()))]),
            DERIVE_URI
        );
        let pairs = candidate_pairs(&derive, &universe);
        assert!(
            pairs
                .iter()
                .any(|(source, target)| (*source, *target) == (e1, e2)),
            "canonical facts MUST 参与推导：{pairs:?}"
        );
        assert!(
            pairs
                .iter()
                .all(|(source, target)| !mixed_ids.contains(source) && !mixed_ids.contains(target)),
            "非 canonical 行 MUST NOT 出现在候选：{pairs:?}"
        );

        let graph = get_json!(
            pool,
            ctx_with(&[
                ("causal_links", Some(vec![link])),
                ("exchange_events", Some(universe)),
                ("exchange_places", Some(vec![place])),
            ]),
            GRAPH_URI
        );
        let edge = graph_edges(&graph)
            .iter()
            .find(|edge| edge["linkId"] == json!(link.to_string()))
            .expect("可见边 MUST 装配");
        assert_eq!(edge["source"], json!(e1.to_string()));
        assert_eq!(edge["target"], json!(mixed.0.to_string()));
        let hidden_node = graph_node(&graph, mixed.0).expect("边端点进节点集");
        assert_eq!(
            hidden_node["label"],
            Value::Null,
            "非 canonical 事件 MUST 无 label（enrich 同谓词）：{hidden_node}"
        );
        let visible_node = graph_node(&graph, e1).expect("canonical 端点");
        assert_eq!(visible_node["label"], json!("M39 canonical 事实一"));
    })
    .await;
}
