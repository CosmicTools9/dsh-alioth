//! basis_invalidation_test — 显式修正失效动作（change `add-cta-investigation-evidence-loop` Task 5）。
//!
//! 覆盖（controller ruling + brief Step 1）：
//! 1. **追加版本**：修正映射/替换金额必经真实 canonical 写径（`materialize_exchange_fact`
//!    同 code 内容变化 ⇒ 追加新版本行，旧行保留；修正不覆盖历史）。
//! 2. **失效为显式动作（非 DB 自动）**：追加新版本后依赖行 MUST 仍无标记——只有显式调用
//!    `invalidate_dependents_tx` 才标 `basis-changed`；追加晚于失效的依赖行同理（无触发器/级联）。
//! 3. **类型化依赖登记机制**：当下已存在的依赖行型全量覆盖——Task 4 候选
//!    `CandidateFact`（in-place timeline 标记）、既有 causal 关系行（`zc_id_event_rr_reason`，
//!    comments 结构件内标记——该表无 JSONB 载体）、交易链/因果候选派生读模型（逐读重算，
//!    摘要声明）。RiskFinding/Lead 为 Task 6/7 预留注册位（本测试为后续扩展基线）。
//! 4. **fail-closed**：替换缺失/非 canonical/跨 code/同 id ⇒ 整体拒绝且零标记。
//! 5. **状态桥**：旧版本由主状态桥标 superseded（`zc_id_stus-trade` 字典供给
//!    `TX-SUPERSEDED` 时写 `zc_id_lifecycle_r_primary-status`；字典未供给 ⇒ 显式跳过并上报）。
//!
//! 纪律：`common::testing` + 真实库；run 级唯一 id 段 + 串行 + 成功/失败均只清本 run；
//! 字典夹具行 id 在本 run 段内（purge 按精确 id 删除，绝不触碰种子字典行）；禁止 TRUNCATE。

use actix_web::dev::Service as _;
use actix_web::{http::Method, test as httptest, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;

const SEGMENT: i64 = 20_000;

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_050_000_000_000_000_000 + micros * 100_000
}

/// 只清本 run（`id ∈ [base, base + SEGMENT)` + 本 suite 专属码前缀）；禁止 TRUNCATE。
/// 晋级产生的 canonical 事实按真实写径码前缀清理（extraction_review_test 同口径）。
async fn purge_run(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for (sql, bounded) in [
        (
            r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 't5-inv-%'"#,
            false,
        ),
        // ext 候选夹具（本 suite 段）
        (
            r#"DELETE FROM ext_cta_extract.candidate_fact WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // materialize 产生的 statement 事实行（bank 叶；本 suite 独占 CAND-M5% 前缀；含 -X 异码腿）
        (
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status"
                WHERE ref_left IN (
                    SELECT id FROM isahl."zc_id_stat-smt-bank" WHERE code LIKE 'CAND-M5%')"#,
            false,
        ),
        (
            r#"DELETE FROM isahl."zc_id_stat-smt-bank" WHERE code LIKE 'CAND-M5%'"#,
            false,
        ),
        // 主状态桥（ref_left 为显式段内夹具行）
        (
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status"
                WHERE ref_left >= $1 AND ref_left < $2"#,
            true,
        ),
        // 晋级写径的模型有效关系桥（同前缀）
        (
            r#"DELETE FROM isahl.zc_id_subjects_rr_account WHERE code LIKE 'CAND-M5B-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl.zc_id_event_rr_bill WHERE code LIKE 'CAND-M5B-%'"#,
            false,
        ),
        // 因果关系行（显式 id 夹具）
        (
            r#"DELETE FROM isahl.zc_id_event_rr_reason WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // 风险发现行（Task 6：RF- 前缀为本 change 独占；invalidation 夹具按段内 id 直插）
        (
            r#"DELETE FROM isahl."zc_id_even-issue" WHERE code LIKE 'RF-%' OR (id >= $1 AND id < $2)"#,
            true,
        ),
        // 继承叶表（候选行等显式 id 夹具）
        (
            r#"DELETE FROM isahl."zc_id_even-log" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // 本 run 段内字典夹具行（TX-SUPERSEDED 测试供给；精确段界 ⇒ 种子行不受影响）
        (
            r#"DELETE FROM isahl."zc_id_stus-trade" WHERE id >= $1 AND id < $2"#,
            true,
        ),
    ] {
        let mut step = ::common::testing::CleanupStep::new(sql);
        if bounded {
            step = step.id(base).id(hi);
        }
        ::common::testing::cleanup_steps(pool, &[step])
            .await
            .expect("清理本 run 夹具 MUST 成功（失败即红，不得静默残留）");
    }
}

macro_rules! with_run {
    ($pool:ident, $base:ident, $body:expr) => {{
        let _serial = SERIAL.lock().await;
        let pool = connect_test_db().await;
        alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
            .await
            .expect("ext 夹具表");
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

/// 真实 canonical 写径（Task 1 单源）：修正 = 同 code 内容变化 ⇒ 追加新版本行。
async fn materialize(pool: &PgPool, code: &str, amount_mark: &str, user_id: i64) -> i64 {
    use alioth_service_exchange_ingest::canonical_fact::{
        materialize_exchange_fact, CanonicalFactInput, CanonicalStepInput,
    };
    use rust_decimal::Decimal;
    let input = CanonicalFactInput {
        code: code.to_string(),
        name: format!("失效测试事实 {code}"),
        comments: None,
        occurred_on: "2026-01-05".to_string(),
        leaf: "bank".to_string(),
        place_id: None,
        subject_id: None,
        account_id: None,
        bill_id: None,
        steps: vec![CanonicalStepInput {
            at: "2026-01-05T09:00:00Z".to_string(),
            step: 1,
            label: Some(code.to_string()),
            amount: Some(Decimal::from_str_exact(amount_mark).expect("金额十进制真值")),
            direction: Some("out".to_string()),
        }],
    };
    let coords = {
        let mut conn = pool.acquire().await.expect("连接");
        ontology_binding::resolve_conn(&mut conn, ("TX", "FHC", "↓_EP"))
            .await
            .expect("解析 canonical 坐标")
    };
    materialize_exchange_fact(pool, input, coords, user_id)
        .await
        .expect("真实晋级写径 MUST 成功")
}

/// Task 4 候选行 promoted 形态（与 mark_candidate_promoted 落点一致）。
async fn insert_promoted_candidate(pool: &PgPool, id: i64, run_id: i64, fact_id: i64) {
    sqlx::query(
        // ext-adapter 载体（migrate-extraction-store-to-ext-adapter）
        r#"INSERT INTO ext_cta_extract.candidate_fact
               (id, code, run_id, file_id, notice, summary, timeline, created_by_id)
           VALUES ($1, $2, $3, $4, '候选：交易', 'rule/v1', $5, 1)"#,
    )
    .bind(id)
    .bind(format!("CF-M5B-{id}"))
    .bind(run_id)
    .bind(1_000_000_000_000_000 + id % 1_000)
    .bind(json!({
        "kind": "candidate-fact",
        "runId": run_id.to_string(),
        "fragmentIds": [(1_000_000_000_000_000 + id % 1_000 + 2).to_string()],
        "proposed": {"kind": "amount", "amountText": "100"},
        "confidence": 0.9,
        "reviewRequired": false,
        "reviewStatus": "promoted",
        "proposer": "rule/v1",
        "proposedAt": "2026-01-06T08:00:00Z",
        "factId": fact_id.to_string(),
        "promotedAt": "2026-01-06T09:00:00Z",
        "reviewerId": "1"
    }))
    .execute(pool)
    .await
    .expect("插入 promoted 候选夹具");
}

/// 既有 causal 关系行（引用旧事实版本的依赖）。
async fn insert_causal_relation(pool: &PgPool, id: i64, fact_id: i64, other_id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_event_rr_reason
               (id, code, notice, ref_left, ref_right, qk_period, created_by_id)
           VALUES ($1, $2, '人工确认因果', $3, $4, 80, 1)"#,
    )
    .bind(id)
    .bind(format!("M5B-REL-{id}"))
    .bind(fact_id)
    .bind(other_id)
    .execute(pool)
    .await
    .expect("插入 causal 关系夹具");
}

/// 非共享表行（对照：canonical 谓词必须拒绝它作为"事实版本"）。
async fn insert_non_canonical_row(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, timeline, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '非 canonical 行', $3, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_GN' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M5B-NC-{id}"))
    .bind(json!({"payload": "not-a-fact"}))
    .execute(pool)
    .await
    .expect("插入非 canonical 行");
}

/// Task 6 风险发现行（`zc_id_even-issue`，`RF-` 码；timeline.inputFactIds 引用事实版本）。
async fn insert_risk_finding(pool: &PgPool, id: i64, fact_id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-issue"
               (id, code, notice, comments, timeline, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '风险发现（夹具）', '金额分拆模式（测试夹具）', $3, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FF' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("RF-M5B-{id}"))
    .bind(json!({
        "ruleVersion": 1,
        "ruleKind": "amount-splitting",
        "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 2},
        "inputFactIds": [fact_id.to_string()],
        "inputStatus": "complete"
    }))
    .execute(pool)
    .await
    .expect("插入风险发现夹具");
}

async fn candidate_timeline(pool: &PgPool, id: i64) -> Value {
    let raw: Option<Value> = sqlx::query_scalar(
        r#"SELECT timeline FROM ext_cta_extract.candidate_fact WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .expect("读候选 timeline");
    raw.expect("候选行 MUST 存在")
}

async fn relation_comments(pool: &PgPool, id: i64) -> Option<String> {
    let row: Option<Option<String>> = sqlx::query_scalar(
        r#"SELECT comments FROM isahl.zc_id_event_rr_reason WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .expect("读关系 comments");
    row.flatten()
}

fn marked_ids(
    summary: &alioth_service_investigation_case::basis_invalidation::InvalidationSummary,
    kind: &str,
) -> Vec<i64> {
    summary
        .marked
        .iter()
        .filter(|m| m.kind == kind)
        .flat_map(|m| m.ids.iter().copied())
        .collect()
}

// ── 1) 显式动作 + 类型化登记 + 状态桥 + 幂等 ─────────────────────────────────

#[tokio::test]
async fn supersede_is_explicit_marks_registered_dependents_and_writes_status_bridge() {
    with_run!(pool, base, async {
        let user_id = 1i64;
        // 真实晋级：v1（金额 100）。
        let code = format!("CAND-M5B-{base}-A");
        let v1 = materialize(&pool, &code, "100", user_id).await;
        let other = materialize(&pool, &format!("CAND-M5B-{base}-B"), "500", user_id).await;

        // 依赖行：promoted 候选 + causal 关系（都引用 v1）。
        let cand = base + 61;
        let rel = base + 62;
        insert_promoted_candidate(&pool, cand, base + 63, v1).await;
        insert_causal_relation(&pool, rel, v1, other).await;

        // 追加修正版本（替换金额 200）⇒ 追加新版本行，旧行保留。
        let v2 = materialize(&pool, &code, "200", user_id).await;
        assert_ne!(v1, v2, "同 code 内容变化 MUST 追加新版本");
        let v1_row: Option<i64> = sqlx::query_scalar(
            r#"SELECT id FROM isahl.zc_id_statement WHERE id = $1 AND deleted_at IS NULL"#,
        )
        .bind(v1)
        .fetch_optional(&pool)
        .await
        .expect("读旧版本");
        assert_eq!(v1_row, Some(v1), "修正不覆盖历史：旧版本行 MUST 仍在");

        // 显式动作证明（非 DB 自动）：版本追加后依赖行仍无标记。
        let pre = candidate_timeline(&pool, cand).await;
        assert_eq!(
            pre["basisStatus"],
            Value::Null,
            "DB MUST NOT 自动失效（追加版本零联动）"
        );
        assert_eq!(
            relation_comments(&pool, rel).await,
            None,
            "DB MUST NOT 自动失效（关系行零联动）"
        );

        // 类型化登记机制：失效前查依赖登记面。
        use alioth_service_investigation_case::basis_invalidation::{
            dependent_registry, invalidate_dependents_tx,
        };
        let kinds: Vec<&str> = dependent_registry()
            .active()
            .iter()
            .map(|k| k.kind)
            .collect();
        assert!(
            kinds.contains(&"candidate_fact"),
            "Task 4 候选 MUST 已注册: {kinds:?}"
        );
        assert!(
            kinds.contains(&"causal_relation"),
            "既有 causal 关系 MUST 已注册: {kinds:?}"
        );
        assert!(
            kinds.contains(&"transaction_chain"),
            "交易链读模型（派生重算）MUST 已注册: {kinds:?}"
        );
        // Task 6 risk_finding 与 Task 7 lead 均已迁入 active（见上方 kinds 断言）。
        let reserved: Vec<&str> = dependent_registry()
            .reserved()
            .iter()
            .map(|k| k.kind)
            .collect();
        assert!(
            !reserved.contains(&"lead"),
            "lead 已迁入 active: {reserved:?}"
        );

        // 字典夹具：TX-SUPERSEDED（id 在本 run 段内 ⇒ purge 精确删除，不触碰种子行）。
        let dict_id = base + 80;
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_stus-retail"
                   (id, code, notice, enable, flag, created_by_id, updated_by_id)
               VALUES ($1, 'TX-SUPERSEDED', '已被替代', true, 'end', 1, 1)"#,
        )
        .bind(dict_id)
        .execute(&pool)
        .await
        .expect("插入状态字典夹具行");

        // 显式失效动作。
        let summary = invalidate_dependents_tx(&pool, v1, v2, user_id)
            .await
            .expect("失效动作 MUST 成功");
        assert_eq!(summary.superseded_id, v1);
        assert_eq!(summary.replacement_id, v2);
        assert_eq!(
            marked_ids(&summary, "candidate_fact"),
            vec![cand],
            "候选依赖 MUST 被标记"
        );
        assert_eq!(
            marked_ids(&summary, "causal_relation"),
            vec![rel],
            "causal 关系依赖 MUST 被标记"
        );
        assert!(
            summary
                .recomputed_read_models
                .contains(&"transaction_chain"),
            "交易链读模型 MUST 声明逐读重算: {:?}",
            summary.recomputed_read_models
        );
        // 状态桥：字典已供给 ⇒ 旧版本标 superseded。
        assert!(
            summary.status_bridge.marked,
            "字典供给时状态桥 MUST 写入: {:?}",
            summary.status_bridge
        );
        let bridge_code: Option<String> =
            common::status::current_status_opt(&pool, v1, "zc_id_stus-trade")
                .await
                .expect("读主状态桥");
        assert_eq!(bridge_code.as_deref(), Some("TX-SUPERSEDED"));

        // DB 落点：候选 timeline in-place 标记（可查询）。
        let post = candidate_timeline(&pool, cand).await;
        assert_eq!(post["basisStatus"], "basis-changed");
        assert_eq!(post["basisChanged"]["supersededId"], json!(v1.to_string()));
        assert_eq!(post["basisChanged"]["replacementId"], json!(v2.to_string()));
        // causal 关系（无 JSONB 载体）⇒ comments 结构件内标记（含双方 id，人读可解析）。
        let rel_comments = relation_comments(&pool, rel).await.expect("关系行 MUST 在");
        assert!(
            rel_comments.contains("basis-changed")
                && rel_comments.contains(&v1.to_string())
                && rel_comments.contains(&v2.to_string()),
            "关系行 MUST 携带 basis-changed 标记: {rel_comments}"
        );

        // 幂等：重复失效零新标记、零重复文本。
        let summary2 = invalidate_dependents_tx(&pool, v1, v2, user_id)
            .await
            .expect("重复失效 MUST 幂等成功");
        assert!(
            marked_ids(&summary2, "candidate_fact").is_empty(),
            "重复失效零新标记"
        );
        assert!(
            marked_ids(&summary2, "causal_relation").is_empty(),
            "重复失效零新标记"
        );
        let rel_comments2 = relation_comments(&pool, rel).await.unwrap();
        assert_eq!(
            rel_comments2.matches("basis-changed").count(),
            1,
            "标记 MUST NOT 重复追加: {rel_comments2}"
        );

        // 追加晚于失效的依赖行：无触发器 ⇒ 未标记；再次显式动作后标记。
        let cand_late = base + 64;
        insert_promoted_candidate(&pool, cand_late, base + 63, v1).await;
        let late_pre = candidate_timeline(&pool, cand_late).await;
        assert_eq!(
            late_pre["basisStatus"],
            Value::Null,
            "晚到依赖 MUST NOT 被 DB 自动标记"
        );
        let summary3 = invalidate_dependents_tx(&pool, v1, v2, user_id)
            .await
            .expect("二次显式动作 MUST 成功");
        assert_eq!(marked_ids(&summary3, "candidate_fact"), vec![cand_late]);
        assert_eq!(
            candidate_timeline(&pool, cand_late).await["basisStatus"],
            "basis-changed"
        );
    });
}

// ── 2) fail-closed：替换缺失/非法 ⇒ 整体拒绝且零标记 ─────────────────────────

#[tokio::test]
async fn invalidation_fails_closed_without_valid_replacement() {
    with_run!(pool, base, async {
        let user_id = 1i64;
        let code_a = format!("CAND-M5B-{base}-A");
        let v1 = materialize(&pool, &code_a, "100", user_id).await;
        let other_code = format!("CAND-M5B-{base}-B");
        let v_other = materialize(&pool, &other_code, "500", user_id).await;
        let ghost = base + 15_000; // 段内未创建行

        let cand = base + 65;
        let rel = base + 66;
        insert_promoted_candidate(&pool, cand, base + 63, v1).await;
        insert_causal_relation(&pool, rel, v1, v_other).await;
        let nc_row = base + 67;
        insert_non_canonical_row(&pool, nc_row).await;

        use alioth_service_investigation_case::basis_invalidation::invalidate_dependents_tx;

        // 替换缺失 ⇒ Err 且零标记。
        let err = invalidate_dependents_tx(&pool, v1, ghost, user_id)
            .await
            .expect_err("替换缺失 MUST fail-closed");
        assert!(
            err.to_string().contains(&ghost.to_string()),
            "错误信息可定位缺失替换: {err}"
        );
        // 事实版本缺失 ⇒ Err。
        let _ = invalidate_dependents_tx(&pool, ghost, v1, user_id)
            .await
            .expect_err("事实版本缺失 MUST fail-closed");
        // 跨 code 替换 ⇒ Err（同业务事实的修正才可替换）。
        let _ = invalidate_dependents_tx(&pool, v1, v_other, user_id)
            .await
            .expect_err("跨 code 替换 MUST fail-closed");
        // 同 id ⇒ Err。
        let _ = invalidate_dependents_tx(&pool, v1, v1, user_id)
            .await
            .expect_err("同 id 替换 MUST fail-closed");
        // 替换行非 canonical（候选/片段等共享行不得充当事实版本）⇒ Err。
        let _ = invalidate_dependents_tx(&pool, v1, nc_row, user_id)
            .await
            .expect_err("非 canonical 替换 MUST fail-closed");
        // 事实版本自身非 canonical ⇒ Err。
        let _ = invalidate_dependents_tx(&pool, nc_row, v1, user_id)
            .await
            .expect_err("非 canonical 事实版本 MUST fail-closed");

        // 全部拒绝后零标记（fail-closed = 无部分写入）。
        let pre = candidate_timeline(&pool, cand).await;
        assert_eq!(pre["basisStatus"], Value::Null, "拒绝路径 MUST 零标记");
        assert_eq!(
            relation_comments(&pool, rel).await,
            None,
            "拒绝路径 MUST 零标记（关系行未动）"
        );
        let bridge: Option<String> =
            common::status::current_status_opt(&pool, v1, "zc_id_stus-trade")
                .await
                .expect("读主状态桥");
        assert_eq!(bridge, None, "拒绝路径 MUST 零状态桥写入");
    });
}

// ── 3) 字典未供给 ⇒ 状态桥显式跳过（真实降级可见，不伪造）────────────────────

#[tokio::test]
async fn status_bridge_degrades_visibly_without_dictionary_row() {
    with_run!(pool, base, async {
        let user_id = 1i64;
        let code = format!("CAND-M5B-{base}-C");
        let v1 = materialize(&pool, &code, "100", user_id).await;
        let v2 = materialize(&pool, &code, "200", user_id).await;
        let cand = base + 68;
        insert_promoted_candidate(&pool, cand, base + 63, v1).await;

        use alioth_service_investigation_case::basis_invalidation::invalidate_dependents_tx;
        let summary = invalidate_dependents_tx(&pool, v1, v2, user_id)
            .await
            .expect("失效动作 MUST 成功");
        assert_eq!(marked_ids(&summary, "candidate_fact"), vec![cand]);
        assert!(
            !summary.status_bridge.marked,
            "字典未供给 ⇒ 桥写径跳过: {:?}",
            summary.status_bridge
        );
        assert!(
            !summary.status_bridge.reason.is_empty(),
            "跳过 MUST 带显式原因（不静默）: {:?}",
            summary.status_bridge
        );
        assert_eq!(
            candidate_timeline(&pool, cand).await["basisStatus"],
            "basis-changed"
        );
    });
}

// ── 4) Task 6：RiskFinding 接入失效登记 —— 修正事实 ⇒ 当前风险标 basis-changed ─

#[tokio::test]
async fn risk_finding_dependents_marked_basis_changed_on_fact_correction() {
    with_run!(pool, base, async {
        let user_id = 1i64;
        // 真实晋级：v1（金额 100）+ 无关事实；修正 = 同 code 追加 v2（金额 200）。
        let code = format!("CAND-M5B-{base}-R");
        let v1 = materialize(&pool, &code, "100", user_id).await;
        let other = materialize(&pool, &format!("CAND-M5B-{base}-RO"), "500", user_id).await;
        let v2 = materialize(&pool, &code, "200", user_id).await;

        // 依赖行：风险发现（inputFactIds 引用 v1）+ 引用无关事实的发现（不得被误标）。
        let finding = base + 71;
        let unrelated = base + 72;
        insert_risk_finding(&pool, finding, v1).await;
        insert_risk_finding(&pool, unrelated, other).await;

        // 失效前：风险行无标记（非 DB 自动，同候选依赖口径）。
        let pre: Value = sqlx::query_scalar(
            r#"SELECT timeline FROM isahl."zc_id_even-issue" WHERE id = $1 AND deleted_at IS NULL"#,
        )
        .bind(finding)
        .fetch_optional(&pool)
        .await
        .expect("读风险 timeline")
        .expect("风险行 MUST 在");
        assert_eq!(
            pre["basisStatus"],
            Value::Null,
            "DB MUST NOT 自动失效（追加版本零联动）"
        );

        // 类型化登记：risk_finding MUST 已从预留位迁入 active；lead 仍为 Task 7 预留。
        use alioth_service_investigation_case::basis_invalidation::{
            dependent_registry, invalidate_dependents_tx,
        };
        let kinds: Vec<&str> = dependent_registry()
            .active()
            .iter()
            .map(|k| k.kind)
            .collect();
        assert!(
            kinds.contains(&"risk_finding"),
            "Task 6 RiskFinding MUST 已注册 active: {kinds:?}"
        );
        let reserved: Vec<&str> = dependent_registry()
            .reserved()
            .iter()
            .map(|k| k.kind)
            .collect();
        assert!(
            !reserved.contains(&"risk_finding") && !reserved.contains(&"lead"),
            "risk_finding 与 lead 均已迁入 active: active={kinds:?} reserved={reserved:?}"
        );

        // 显式失效动作 ⇒ 风险发现标 basis-changed（in-place timeline 载体）。
        let summary = invalidate_dependents_tx(&pool, v1, v2, user_id)
            .await
            .expect("失效动作 MUST 成功");
        assert_eq!(
            marked_ids(&summary, "risk_finding"),
            vec![finding],
            "引用被替代事实的风险发现 MUST 被标记: {:?}",
            summary.marked
        );

        // DB 落点：timeline in-place 标记（superseded/replacement 可解析）。
        let post: Value = sqlx::query_scalar(
            r#"SELECT timeline FROM isahl."zc_id_even-issue" WHERE id = $1 AND deleted_at IS NULL"#,
        )
        .bind(finding)
        .fetch_optional(&pool)
        .await
        .expect("读风险 timeline")
        .expect("风险行 MUST 在");
        assert_eq!(post["basisStatus"], "basis-changed");
        assert_eq!(post["basisChanged"]["supersededId"], json!(v1.to_string()));
        assert_eq!(post["basisChanged"]["replacementId"], json!(v2.to_string()));

        // 无关事实的风险发现不受影响。
        let other_timeline: Value = sqlx::query_scalar(
            r#"SELECT timeline FROM isahl."zc_id_even-issue" WHERE id = $1 AND deleted_at IS NULL"#,
        )
        .bind(unrelated)
        .fetch_optional(&pool)
        .await
        .expect("读无关风险 timeline")
        .expect("无关风险行 MUST 在");
        assert_eq!(other_timeline["basisStatus"], Value::Null, "无关依赖零误标");

        // 幂等：重复失效零新标记。
        let summary2 = invalidate_dependents_tx(&pool, v1, v2, user_id)
            .await
            .expect("重复失效 MUST 幂等成功");
        assert!(
            marked_ids(&summary2, "risk_finding").is_empty(),
            "重复失效零新标记"
        );
    });
}

// ── HTTP 端点（close-evidence-chain-write-paths：POST /basis-invalidation）────

async fn http_call(pool: &PgPool, method: Method, uri: &str, body: Option<Value>) -> (u16, Value) {
    let ctx = RequestContext::with_username(1, "t5-inv@local", "t5-inv");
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

/// HTTP 面：同 code 双版本 → 依赖标记；异 code/同 id ⇒ 4xx 零标记；重放幂等。
#[tokio::test]
async fn basis_invalidation_endpoint_marks_and_fails_closed_over_http() {
    with_run!(pool, base, async {
        let user_id = 1i64;
        // 授权夹具：admin 对 risk_findings 集合的 update（端点授权依赖写集）。
        common::ngac_grants::ensure_org_resource_coverage(&pool, &["risk_findings".to_string()])
            .await
            .expect("注册 risk_findings 集合 OA");
        common::ngac_grants::grant_rights(&pool, "risk_findings", 0, "admin", &["update"])
            .await
            .expect("授予 admin 集合 update 权利");
        // 用户 1 挂接 admin UA（无挂接 ⇒ 授权判定恒拒）。
        let ua: i64 = sqlx::query_scalar(
            "SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name = 'admin' AND deleted_at IS NULL ORDER BY id LIMIT 1",
        )
        .fetch_one(&pool)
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
        .bind(format!("t5-inv-admin-1-{ua}"))
        .bind(ua)
        .execute(&pool)
        .await
        .expect("挂接 admin UA");
        let code = format!("CAND-M5H-{base}");
        let v1 = materialize(&pool, &code, "100", user_id).await;
        let v2 = materialize(&pool, &code, "250", user_id).await;
        let cand = base + 71;
        insert_promoted_candidate(&pool, cand, base + 72, v1).await;

        // 同 id ⇒ 400（fail-closed）。
        let (s, body) = http_call(
            &pool,
            Method::POST,
            "/service/investigation-case/basis-invalidation",
            Some(json!({
                "supersededFactId": v1.to_string(),
                "replacementFactId": v1.to_string(),
            })),
        )
        .await;
        assert_eq!(s, 400, "{body}");

        // 合法双版本 ⇒ 200 + 候选标记 basis-changed。
        let (s, body) = http_call(
            &pool,
            Method::POST,
            "/service/investigation-case/basis-invalidation",
            Some(json!({
                "supersededFactId": v1.to_string(),
                "replacementFactId": v2.to_string(),
            })),
        )
        .await;
        assert_eq!(s, 200, "{body}");
        assert_eq!(body["data"]["supersededId"], v1.to_string());
        assert_eq!(body["data"]["replacementId"], v2.to_string());
        let timeline = candidate_timeline(&pool, cand).await;
        assert_eq!(timeline["basisStatus"], "basis-changed");

        // 重放 ⇒ 幂等（零新标记，200）。
        let (s, body) = http_call(
            &pool,
            Method::POST,
            "/service/investigation-case/basis-invalidation",
            Some(json!({
                "supersededFactId": v1.to_string(),
                "replacementFactId": v2.to_string(),
            })),
        )
        .await;
        assert_eq!(s, 200, "{body}");

        // 异 code ⇒ 400。
        let other = materialize(&pool, &format!("CAND-M5H-{base}-X"), "900", user_id).await;
        let (s, body) = http_call(
            &pool,
            Method::POST,
            "/service/investigation-case/basis-invalidation",
            Some(json!({
                "supersededFactId": v1.to_string(),
                "replacementFactId": other.to_string(),
            })),
        )
        .await;
        assert_eq!(s, 400, "{body}");
    });
}
