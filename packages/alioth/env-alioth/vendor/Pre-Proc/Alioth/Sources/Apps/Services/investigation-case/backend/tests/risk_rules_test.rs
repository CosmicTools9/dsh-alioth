//! risk_rules_test — 四类确定性风险发现（change `add-cta-investigation-evidence-loop` Task 6）。
//!
//! 覆盖（brief Step 1 + design D6 + delta「Versioned deterministic risk detection」）：
//! 1. **版本化规则配置**：`GET /risk-rules` 列四类内建规则（kind/默认参数/默认严重度码）；
//!    `POST /risk-rules` 创建结构化参数配置版本（id 字符串、code `RR-` 前缀、版本递增）；
//!    非法 kind / 未声明参数键 / 任意脚本字段（expression）⇒ 400（首版不开放任意脚本）。
//! 2. **金额分拆可复算**：同主体窗口内 ≥ min_count 笔、每笔 ≤ 阈值、合计 > 阈值 ⇒ 命中
//!    （输出窗口/命中交易/阈值）；同输入重放同结果；单笔超阈值 / 次数不足 ⇒ 误报为零。
//! 3. **快速过手 / 循环回流暴露路径**：过手输出 [中间主体, 去向主体] 路径 + 金额 + 耗时；
//!    回流输出 [A, B, A] 完整路径（起点=终点）；金额比例不足 ⇒ 零命中。
//! 4. **跨文档矛盾引用双方片段**：同 code 业务事实在**不同原件**（两条可见来源链）下的
//!    金额/主体/时间差异 ⇒ finding 链接双方片段并给出差异原值/真值；同原件 ⇒ 不算跨文档。
//! 5. **不可见输入 ⇒ 「输入不完整」**：可见集为空/可用锚缺失 ⇒ `inputStatus=incomplete`
//!    且零 findings，绝不以隐藏记录数量/候选缺失推断存在（Review Focus 4）；
//!    部分可见时只在可见子集上计算，命中不泄露不可见模式。
//! 6. **字段载体**：finding 落 `zc_id_even-issue`（`RF-` 码前缀），严重度
//!    `lk_severity→zc_id_leve-severity`、类别 `ck_category→zc_id_cate-issue`、
//!    规则版本/参数/输入事实/片段写 timeline（**对象**形态——canonical 判据要求数组 ⇒
//!    风险行永不满足 canonical 谓词）、comments 只存人读理由；初始状态经
//!    `zc_id_stus-event`（`risk-new`）写主状态桥；字典行未供给 ⇒ 显式降级可见（不伪造）。
//! 7. **派生 DTO**：置信度/证据强度为派生 DTO（不假定 `lk_risk` 列）；输入事实不再可见 ⇒
//!    列表项 `inputStatus=incomplete`（不披露隐藏计数）。
//!
//! 纪律：`common::testing` + 真实库；run 级唯一 id 段 + 串行 + 成功/失败均只清本 run
//! （finding 行按 `RF-` 码前缀——该前缀为本 suite 独占；字典夹具按精确段界）；禁 TRUNCATE。

use actix_web::dev::Service as _;
use actix_web::{http::Method, test as httptest, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;

const SEGMENT: i64 = 20_000;
const UA_PREFIX: &str = "t6-risk-";

/// finding/规则行码前缀（`RF-` 落 even-issue；`RR-` 落 form-condition）。
/// 两表在本 change 前均零占用（专用载体），测试库清理按前缀覆盖本 change 全部行。
const FINDING_PREFIX: &str = "RF-";
const RULE_PREFIX: &str = "RR-";

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// `zc_id_even-issue` 行投影：lk_severity / ck_category / timeline / comments / notice /
/// dk_scene / dk_factor / dk_function。
type FindingRow = (
    Option<i64>,
    Option<i64>,
    Value,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_150_000_000_000_000_000 + micros * 100_000
}

/// 只清本 run：finding 行按独占码前缀；夹具行按精确段界；禁 TRUNCATE。
/// 删除序遵守 FK（OA → 业务行 → 字典 → NGAC 用户夹具 → auth_users）。
async fn purge_run(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for (sql, bounded) in [
        // 跨套件残留自愈：exchange-ingest canonical_fact_test 中断/失败时遗留的
        // T1-CANON statement 事实会进入本套件的 canonical 可见集（union 读径），
        // 破坏「缺口 ⇒ incomplete」类全局断言——按独占前缀清理（幂等）。
        (
            r#"DELETE FROM isahl.zc_id_statement WHERE code LIKE 'T1-CANON-%'"#,
            false,
        ),
        // 主状态桥：finding 行（RF- 前缀）+ 段内夹具行
        (
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status"
                WHERE ref_left IN (
                    SELECT id FROM isahl."zc_id_even-issue" WHERE code LIKE 'RF-%'
                )"#,
            false,
        ),
        (
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status"
                WHERE ref_left >= $1 AND ref_left < $2"#,
            true,
        ),
        // 行 OA：写径为本 suite 非 admin 用户创建的锚 + RF/RR 行锚 + 显式前缀锚
        //（先于业务行删除，满足 ngac_object_attribute 双向 FK）。
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute
                WHERE created_by_id IN (
                    SELECT id FROM isahl_auth.auth_users WHERE username LIKE 't6-risk-%'
                )"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute
                WHERE o_name LIKE 'risk_findings-%'
                  AND fk_resource IN (
                    SELECT id FROM isahl."zc_id_even-issue" WHERE code LIKE 'RF-%'
                )"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute
                WHERE o_name LIKE 'risk_rules-%'
                  AND fk_resource IN (
                    SELECT id FROM isahl."zc_id_form-mapping" WHERE code LIKE 'RR-%'
                )"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE o_name LIKE 't6-risk-%'"#,
            false,
        ),
        // 风险发现行（RF- 前缀为本 suite 独占；even-issue 现无其他占用方）
        (
            r#"DELETE FROM isahl."zc_id_even-issue" WHERE code LIKE 'RF-%'"#,
            false,
        ),
        // even-issue / even-log 段内夹具（候选/片段/原件回执）
        (
            r#"DELETE FROM isahl."zc_id_even-issue" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_even-log" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // canonical 事实（真实晋级路径产生的按本 suite 前缀；段内直插行按段界）
        (
            r#"DELETE FROM isahl.zc_id_event WHERE code LIKE 'CAND-T6-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl.zc_id_event WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // 抽取管线夹具（ext-adapter 载体，段内）
        (
            r#"DELETE FROM ext_cta_extract.extraction_run WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM ext_cta_extract.content_fragment WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM ext_cta_extract.candidate_fact WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM ext_cta_source.source_artifact WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // 规则配置行（RR- 前缀；zc_id_form-mapping 为本 change 风险规则专用载体）
        (
            r#"DELETE FROM isahl."zc_id_form-mapping" WHERE code LIKE 'RR-%'"#,
            false,
        ),
        // 字典夹具行（精确段界 ⇒ 种子行不受影响）
        (
            r#"DELETE FROM isahl."zc_id_cate-issue" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_leve-severity" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            // 恢复被降级用例软删的 ns 种子状态行（`seed-alioth-risk-status.sql`，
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
        // 标量真值夹具（段内精确 id；observation 同口径）
        (
            r#"DELETE FROM isahl."zc_id_scal-date" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_scal-amount" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // NGAC 用户夹具（本 suite UA 前缀；最后清 auth_users）
        (
            r#"DELETE FROM isahl_auth.ngac_prohibition WHERE o_name LIKE 't6-risk-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 't6-risk-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 't6-risk-%'"#,
            false,
        ),
        // 审计行先于用户删除（audit_logs.user_id FK 引用 auth_users；服务写径会产生审计行）
        (
            r#"DELETE FROM isahl_audit.audit_logs WHERE user_id IN (SELECT id FROM isahl_auth.auth_users WHERE username LIKE 't6-risk-%')"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.auth_users WHERE username LIKE 't6-risk-%'"#,
            false,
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
        alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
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

// ── 夹具 ─────────────────────────────────────────────────────────────────────

/// canonical 事实直插夹具（observation_visibility_test 同口径；精确控制锚与时间）。
#[allow(clippy::too_many_arguments)]
async fn insert_fact(
    pool: &PgPool,
    id: i64,
    code: &str,
    date_mark: Option<&str>,
    date_scalar_id: Option<i64>,
    subject: Option<i64>,
    amount_scalar_id: Option<i64>,
    amount_mark: Option<&str>,
    at: &str,
) {
    let mut step = json!({"at": at, "step": 1, "label": code});
    if let Some(a) = amount_scalar_id {
        step["amountId"] = json!(a.to_string());
    }
    let timeline = json!([step]);
    if let Some(mark) = date_mark {
        let date_id = date_scalar_id.expect("date_mark 需同时给出 date_scalar_id");
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_scal-date" (id, mark, created_at, updated_at, created_by_id)
               VALUES ($1, $2::numeric, NOW(), NOW(), 1)"#,
        )
        .bind(date_id)
        .bind(mark)
        .execute(pool)
        .await
        .expect("插入日期标量真值");
    }
    if let Some(mark) = amount_mark {
        let amount_id = amount_scalar_id.expect("amount_mark 需同时给出 amount_scalar_id");
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_scal-amount" (id, mark, created_at, updated_at, created_by_id)
               VALUES ($1, $2::numeric, NOW(), NOW(), 1)"#,
        )
        .bind(amount_id)
        .bind(mark)
        .execute(pool)
        .await
        .expect("插入金额标量真值");
    }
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
    .bind(date_scalar_id)
    .bind(subject)
    .bind(&timeline)
    .execute(pool)
    .await
    .expect("插入 canonical 事实夹具");
}

/// promoted 候选（basis_invalidation_test 同口径；timeline 携带 runId/fragmentIds/factId）。
async fn insert_candidate(pool: &PgPool, id: i64, run_id: i64, fact_id: i64, fragment_ids: &[i64]) {
    let fragments: Vec<String> = fragment_ids.iter().map(|f| f.to_string()).collect();
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.candidate_fact
               (id, code, run_id, file_id, notice, summary, timeline, created_by_id)
           VALUES ($1, $2, $3, 0, '候选：交易', 'rule/v1', $4, 1)"#,
    )
    .bind(id)
    .bind(format!("CF-T6-{id}"))
    .bind(run_id)
    .bind(json!({
        "kind": "candidate-fact",
        "runId": run_id.to_string(),
        "fragmentIds": fragments,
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

/// 片段夹具（FR- 行；timeline.locator 与抽取写径形状一致）。
async fn insert_fragment(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.content_fragment
               (id, code, run_id, file_id, notice, timeline, created_by_id)
           VALUES ($1, $2, 0, 0, '片段', $3, 1)"#,
    )
    .bind(id)
    .bind(format!("FR-T6-{id}"))
    .bind(
        json!({"locator": {"type": "text", "line": 1, "lineEnd": 2, "charStart": 0, "charEnd": 8}}),
    )
    .execute(pool)
    .await
    .expect("插入片段夹具");
}

/// 抽取运行夹具（XR- 行；meta.pipeline.artifactId 投影与链读径一致）。
async fn insert_run(pool: &PgPool, id: i64, artifact_id: i64) {
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.extraction_run
               (id, code, notice, meta, created_by_id)
           VALUES ($1, $2, '抽取运行', $3, 1)"#,
    )
    .bind(id)
    .bind(format!("XR-T6-{id}"))
    .bind(json!({"pipeline": {"artifactId": artifact_id.to_string()}}))
    .execute(pool)
    .await
    .expect("插入抽取运行夹具");
}

/// 原件回执夹具（SA- 行；段内显式 id）。
async fn insert_artifact(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO ext_cta_source.source_artifact
               (id, code, file_id, classification, timeline, created_by_id)
           VALUES ($1, $2, 0, '原件回执', $3, 1)"#,
    )
    .bind(id)
    .bind(format!("SA-T6-{id}"))
    .bind(json!({"kind": "source-artifact"}))
    .execute(pool)
    .await
    .expect("插入原件回执夹具");
}

/// 字典夹具行（精确段界 id；生产行由 Task 7 幂等种子供给，运行期零建行）。
/// SQL 静态三分支（表名列名为字面量，无动态拼串；列形随各表 schema 实测）。
async fn insert_dict_row(pool: &PgPool, table: &str, id: i64, code: &str, notice: &str) {
    let outcome = match table {
        // zc_id_cate-issue：有 enable 无 flag。
        "cate" => {
            sqlx::query(
                r#"INSERT INTO isahl."zc_id_cate-issue"
                       (id, code, notice, enable, created_by_id, updated_by_id)
                   VALUES ($1, $2, $3, true, 1, 1) ON CONFLICT DO NOTHING"#,
            )
            .bind(id)
            .bind(code)
            .bind(notice)
            .execute(pool)
            .await
        }
        // zc_id_leve-severity：无 enable/flag（lv_value 可空）。
        "severity" => {
            sqlx::query(
                r#"INSERT INTO isahl."zc_id_leve-severity"
                       (id, code, notice, created_by_id, updated_by_id)
                   VALUES ($1, $2, $3, 1, 1) ON CONFLICT DO NOTHING"#,
            )
            .bind(id)
            .bind(code)
            .bind(notice)
            .execute(pool)
            .await
        }
        // zc_id_stus-event：enable + flag（basis_invalidation_test 同形）。
        "status" => {
            sqlx::query(
                r#"INSERT INTO isahl."zc_id_stus-event"
                       (id, code, notice, enable, flag, created_by_id, updated_by_id)
                   VALUES ($1, $2, $3, true, 'end', 1, 1) ON CONFLICT DO NOTHING"#,
            )
            .bind(id)
            .bind(code)
            .bind(notice)
            .execute(pool)
            .await
        }
        other => panic!("未知字典表 {other}"),
    };
    outcome.expect("插入字典夹具行");
}

/// 让某状态码在用例期间"未供给"：软删其现行。标准流程的 ns 种子套件会供给 `risk-*` 九行
/// （`seed-alioth-risk-status.sql`），验证降级的用例须自行制造缺行；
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

/// 集合 OA + admin 授权（生产同源注册；case_crud_test 同口径）。
async fn setup_ngac(pool: &PgPool) {
    common::ngac_grants::ensure_org_resource_coverage(
        pool,
        &["risk_rules".to_string(), "risk_findings".to_string()],
    )
    .await
    .expect("注册 risk_rules/risk_findings 集合 OA");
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
    for rt in ["risk_rules", "risk_findings"] {
        common::ngac_grants::grant_rights(
            pool,
            rt,
            0,
            "admin",
            &["create", "read", "update", "delete"],
        )
        .await
        .expect("授予 admin 权利");
    }
}

/// 非 admin 调查员：专用 UA + 逐资源集合读（可见性测试用；observation 同口径）。
async fn setup_investigator(pool: &PgPool, user_id: i64, resource_types: &[&str]) -> String {
    let ua = format!("{UA_PREFIX}investigator");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_attribute
               (id, o_name, fk_policy_class, created_at, updated_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1,
                  (SELECT fk_policy_class FROM isahl_auth.ngac_user_attribute
                    WHERE o_name = 'admin' AND deleted_at IS NULL LIMIT 1),
                  NOW(), NOW(), 1
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_user_attribute WHERE o_name = $1 AND deleted_at IS NULL)"#,
    )
    .bind(&ua)
    .execute(pool)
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
    .bind(user_id)
    .execute(pool)
    .await
    .expect("挂接调查员用户");
    for rt in resource_types {
        common::ngac_grants::grant_rights(pool, rt, 0, &ua, &["read"])
            .await
            .expect("授予集合读");
    }
    ua
}

/// 行 OA + 行级 read 授权（可见事实才有 OA；observation 同口径）。
async fn make_fact_visible(pool: &PgPool, ua: &str, fact_id: i64) {
    common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("{UA_PREFIX}fact-{fact_id}"),
            resource_type: "exchange_events",
            resource_id: fact_id,
            resource_identifier: Some("exchange_events"),
            created_by: Some(1),
            policy_class_name: Some("default"),
        },
    )
    .await
    .expect("注册事实行 OA");
    common::ngac_grants::grant_rights(pool, "exchange_events", fact_id, ua, &["read"])
        .await
        .expect("授予事实行读");
}

/// 真实注册路由调用（ctx 注入；case_crud_test 同口径）。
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

async fn create_config(pool: &PgPool, user: i64, body: Value) -> (u16, Value) {
    call(
        pool,
        user,
        Method::POST,
        "/service/investigation-case/risk-rules",
        Some(body),
    )
    .await
}

// ── 1) 版本化规则配置目录 + CRUD + 校验 ──────────────────────────────────────

#[tokio::test]
async fn catalog_lists_four_builtins_and_creates_versioned_configs() {
    with_run!(pool, _base, async {
        let user = 1i64;
        setup_ngac(&pool).await;

        // 目录：四类内建规则 + 默认参数/严重度 + 引擎版本（尚未有持久化配置 ⇒ config=null）。
        let (s, catalog) = call(
            &pool,
            user,
            Method::GET,
            "/service/investigation-case/risk-rules",
            None,
        )
        .await;
        assert_eq!(s, 200, "{catalog}");
        let catalog = &catalog["data"];
        let rules = catalog["rules"].as_array().expect("rules 数组");
        assert_eq!(rules.len(), 4, "四类确定性规则: {catalog}");
        let kinds: Vec<&str> = rules.iter().map(|r| r["kind"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            vec![
                "amount-splitting",
                "rapid-pass-through",
                "circular-return",
                "cross-document-contradiction"
            ]
        );
        for r in rules {
            assert!(r["label"].as_str().is_some(), "每类规则带人读标签: {r}");
            assert!(r["defaultParams"].is_object(), "默认结构化参数: {r}");
            assert!(
                r["defaultSeverityCode"].as_str().is_some(),
                "默认严重度码: {r}"
            );
            assert!(
                r["categoryCode"].as_str().unwrap().starts_with("risk-"),
                "类别码契约: {r}"
            );
            assert!(r["config"].is_null(), "无配置 ⇒ config=null: {r}");
        }
        assert_eq!(
            catalog["ruleEngineVersion"],
            json!(1),
            "规则引擎版本（首版 v1）"
        );

        // POST：为金额分拆创建 v1 配置（typed params；金额以字符串承载十进制真值）。
        let (s, created) = create_config(
            &pool,
            user,
            json!({
                "kind": "amount-splitting",
                "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 3},
                "severityCode": "ncr-major",
                "enabled": true
            }),
        )
        .await;
        assert_eq!(s, 200, "{created}");
        let cfg = &created["data"];
        assert!(!cfg["id"].as_str().expect("id MUST be string").is_empty());
        let cfg_code = cfg["code"].as_str().expect("code").to_string();
        assert!(
            cfg_code.starts_with(RULE_PREFIX),
            "配置行 code 前缀 RR-T6-: {cfg_code}"
        );
        assert_eq!(cfg["kind"], "amount-splitting");
        assert_eq!(cfg["version"], json!(1), "首版 = v1");
        assert_eq!(cfg["params"]["windowDays"], json!(7));
        assert_eq!(
            cfg["params"]["amountThreshold"],
            json!("100"),
            "金额参数字符串承载"
        );
        assert_eq!(cfg["params"]["minCount"], json!(3));
        assert_eq!(cfg["enabled"], json!(true));
        assert_eq!(cfg["severityCode"], "ncr-major");

        // v2：同 kind 再建一版 ⇒ 版本递增，目录 config 指向最新版。
        let (s, created2) = create_config(
            &pool,
            user,
            json!({
                "kind": "amount-splitting",
                "params": {"windowDays": 14, "amountThreshold": "200", "minCount": 4}
            }),
        )
        .await;
        assert_eq!(s, 200, "{created2}");
        assert_eq!(created2["data"]["version"], json!(2), "版本递增");
        let (s, catalog2) = call(
            &pool,
            user,
            Method::GET,
            "/service/investigation-case/risk-rules",
            None,
        )
        .await;
        assert_eq!(s, 200);
        let rules2 = catalog2["data"]["rules"].as_array().unwrap();
        let splitting = rules2
            .iter()
            .find(|r| r["kind"] == "amount-splitting")
            .unwrap();
        assert_eq!(
            splitting["config"]["id"].as_str(),
            Some(created2["data"]["id"].as_str().unwrap()),
            "目录 config MUST 指向最新版"
        );
        assert_eq!(splitting["config"]["version"], json!(2));

        // fail-closed 校验：未知 kind / 未声明参数键 / 任意脚本字段 / 非法取值 ⇒ 400。
        let (s, err) =
            create_config(&pool, user, json!({"kind": "free-script", "params": {}})).await;
        assert_eq!(s, 400, "未知 kind 拒绝: {err}");
        let (s, err) = create_config(
            &pool,
            user,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "expression": "script"}}),
        )
        .await;
        assert_eq!(s, 400, "任意脚本字段（expression）首版 MUST 拒绝: {err}");
        let (s, err) = create_config(
            &pool,
            user,
            json!({"kind": "amount-splitting", "params": {"windowDays": 0, "amountThreshold": "100", "minCount": 3}}),
        )
        .await;
        assert_eq!(s, 400, "windowDays=0 非法: {err}");
        let (s, err) = create_config(
            &pool,
            user,
            json!({"kind": "rapid-pass-through", "params": {"windowMinutes": 60, "amountRatio": "1.5"}}),
        )
        .await;
        assert_eq!(s, 400, "amountRatio>1 非法: {err}");
        let (s, err) = create_config(
            &pool,
            user,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 1}}),
        )
        .await;
        assert_eq!(s, 400, "minCount<2 非法（分拆至少两笔）: {err}");
    });
}

// ── 2) 金额分拆：可复算命中 + 边界误报 ──────────────────────────────────────

#[tokio::test]
async fn amount_splitting_hit_is_reproducible_and_miss_stays_silent() {
    with_run!(pool, base, async {
        let user = 1i64;
        setup_ngac(&pool).await;

        // 主体 S1：窗口内 3 笔（90/90/90），阈值 100、minCount 3、窗口 7 天 ⇒ 命中。
        let s1 = base + 100;
        let f1 = base + 1;
        let f2 = base + 2;
        let f3 = base + 3;
        let off = base + 10_000; // 金额标量 id = base+10_000+K：落在 purge 段界内（`base % 1e8` 会落到段外且仅 1000 个取值，必然跨 run 泄漏/碰撞）
        insert_fact(
            &pool,
            f1,
            &format!("T6-S1-{f1}"),
            Some("20260101"),
            Some(base + 31),
            Some(s1),
            Some(off + 1),
            Some("90"),
            "2026-01-01T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            f2,
            &format!("T6-S1-{f2}"),
            Some("20260103"),
            Some(base + 32),
            Some(s1),
            Some(off + 2),
            Some("90"),
            "2026-01-03T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            f3,
            &format!("T6-S1-{f3}"),
            Some("20260105"),
            Some(base + 33),
            Some(s1),
            Some(off + 3),
            Some("90"),
            "2026-01-05T09:00:00Z",
        )
        .await;
        // 主体 S2：单笔 500（超阈值）⇒ 不参与、不误报。
        let s2 = base + 101;
        let f4 = base + 4;
        insert_fact(
            &pool,
            f4,
            &format!("T6-S2-{f4}"),
            Some("20260102"),
            Some(base + 34),
            Some(s2),
            Some(off + 4),
            Some("500"),
            "2026-01-02T09:00:00Z",
        )
        .await;

        let (s, created) = create_config(
            &pool,
            user,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 3}}),
        )
        .await;
        assert_eq!(s, 200, "{created}");
        let cfg_id = created["data"]["id"].as_str().unwrap().to_string();

        let uri = format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate");
        let (s, eval) = call(&pool, user, Method::POST, &uri, None).await;
        assert_eq!(s, 200, "{eval}");
        let dto = &eval["data"];
        assert_eq!(dto["kind"], "amount-splitting");
        assert_eq!(dto["ruleVersion"], json!(1));
        assert_eq!(dto["inputStatus"], "complete", "可见输入齐备 ⇒ complete");

        let findings = dto["findings"].as_array().expect("findings 数组");
        assert_eq!(findings.len(), 1, "仅 S1 命中: {dto}");
        let f = &findings[0];
        assert_eq!(f["kind"], "amount-splitting");
        let hit_ids: Vec<&str> = f["inputFactIds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(hit_ids.len(), 3, "窗口内三笔全部命中");
        assert!(hit_ids.contains(&f1.to_string().as_str()));
        assert!(hit_ids.contains(&f2.to_string().as_str()));
        assert!(hit_ids.contains(&f3.to_string().as_str()));
        assert!(
            !hit_ids.contains(&f4.to_string().as_str()),
            "超阈值单笔不参与"
        );
        assert_eq!(
            f["window"],
            json!(["2026-01-01", "2026-01-05"]),
            "输出窗口（日期文本）"
        );
        assert_eq!(
            f["subjectPath"],
            json!([s1.to_string()]),
            "主体路径（string 承载）"
        );
        assert_eq!(
            f["amounts"],
            json!(["90", "90", "90"]),
            "金额十进制真值（字符串）"
        );
        assert!(
            f["reason"].as_str().unwrap().contains("阈值"),
            "自然语言理由携带阈值语义"
        );
        assert!(f["id"].as_str().is_some(), "id 字符串承载");
        assert!(
            f["code"].as_str().unwrap().starts_with(FINDING_PREFIX),
            "finding 码前缀 RF-"
        );

        // 可复算：同输入重放 ⇒ 同一窗口/事实集/金额（id/时间戳之外的确定性内容一致）。
        let (s, eval2) = call(&pool, user, Method::POST, &uri, None).await;
        assert_eq!(s, 200, "{eval2}");
        let f2dto = &eval2["data"]["findings"][0];
        assert_eq!(
            f2dto["inputFactIds"], f["inputFactIds"],
            "同输入重放同命中集"
        );
        assert_eq!(f2dto["window"], f["window"]);
        assert_eq!(f2dto["amounts"], f["amounts"]);
        assert_eq!(f2dto["reason"], f["reason"], "理由确定性（同输入同文案）");

        // 边界：第四笔 200（> 阈值）加入 S1 ⇒ 命中子集仍是原三笔（不因新记录变形）。
        let f5 = base + 5;
        insert_fact(
            &pool,
            f5,
            &format!("T6-S1-{f5}"),
            Some("20260104"),
            Some(base + 35),
            Some(s1),
            Some(off + 5),
            Some("200"),
            "2026-01-04T09:00:00Z",
        )
        .await;
        let (s, eval3) = call(&pool, user, Method::POST, &uri, None).await;
        assert_eq!(s, 200, "{eval3}");
        let f3dto = &eval3["data"]["findings"][0];
        let ids3: Vec<&str> = f3dto["inputFactIds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(ids3.len(), 3, "每笔 ≤ 阈值约束：200 的那笔不进入命中");
        assert!(!ids3.contains(&f5.to_string().as_str()));

        // 误报边界：minCount 不满足（2 笔）⇒ 零 findings、输入仍 complete。
        let s3 = base + 102;
        let f6 = base + 6;
        let f7 = base + 7;
        insert_fact(
            &pool,
            f6,
            &format!("T6-S3-{f6}"),
            Some("20260101"),
            Some(base + 36),
            Some(s3),
            Some(off + 6),
            Some("90"),
            "2026-01-01T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            f7,
            &format!("T6-S3-{f7}"),
            Some("20260102"),
            Some(base + 37),
            Some(s3),
            Some(off + 7),
            Some("90"),
            "2026-01-02T09:00:00Z",
        )
        .await;
        let (s, eval4) = call(&pool, user, Method::POST, &uri, None).await;
        assert_eq!(s, 200, "{eval4}");
        let dtos4 = eval4["data"]["findings"].as_array().unwrap();
        assert_eq!(dtos4.len(), 1, "S3 两笔不足 minCount ⇒ 仍只有 S1 命中");
        assert_ne!(
            dtos4[0]["subjectPath"],
            json!([s3.to_string()]),
            "S3 不产生误报"
        );
    });
}

// ── 3) 快速过手 / 循环回流：路径与耗时（夹具隔离，两测试互不串扰）────────────

#[tokio::test]
async fn rapid_pass_through_exposes_path_elapsed_and_ratio_boundary() {
    with_run!(pool, base, async {
        let user = 1i64;
        setup_ngac(&pool).await;
        let off = base + 10_000; // 金额标量 id 落在 purge 段界内（评审 Fix 2）

        // 过手：M 于 09:00 收 100；X 于 09:20 收 95（比例 0.9，窗口 60 分钟）。
        let m = base + 110;
        let x = base + 111;
        let pf1 = base + 10;
        let pf2 = base + 11;
        insert_fact(
            &pool,
            pf1,
            &format!("T6-PT-{pf1}"),
            Some("20260106"),
            Some(base + 40),
            Some(m),
            Some(off + 10),
            Some("100"),
            "2026-01-06T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            pf2,
            &format!("T6-PT-{pf2}"),
            Some("20260106"),
            Some(base + 41),
            Some(x),
            Some(off + 11),
            Some("95"),
            "2026-01-06T09:20:00Z",
        )
        .await;

        let (s, pt) = create_config(
            &pool,
            user,
            json!({"kind": "rapid-pass-through", "params": {"windowMinutes": 60, "amountRatio": "0.9"}}),
        )
        .await;
        assert_eq!(s, 200, "{pt}");
        let pt_id = pt["data"]["id"].as_str().unwrap().to_string();

        let (s, ept) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{pt_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{ept}");
        let pt_findings = ept["data"]["findings"].as_array().unwrap();
        assert_eq!(pt_findings.len(), 1, "过手一对命中: {ept}");
        let ptf = &pt_findings[0];
        assert_eq!(
            ptf["subjectPath"],
            json!([m.to_string(), x.to_string()]),
            "过手路径 = [中间主体, 去向主体]"
        );
        assert_eq!(
            ptf["inputFactIds"],
            json!([pf1.to_string(), pf2.to_string()]),
            "路径事实按时间序"
        );
        assert_eq!(ptf["elapsedSeconds"], json!(1200), "耗时秒（09:00→09:20）");
        assert_eq!(ptf["amounts"], json!(["100", "95"]));
        assert!(ptf["reason"].as_str().unwrap().contains("快速过手"));

        // 边界：超时间窗（60 分钟外）⇒ 零命中。
        let pf3 = base + 12;
        insert_fact(
            &pool,
            pf3,
            &format!("T6-PT-{pf3}"),
            Some("20260106"),
            Some(base + 42),
            Some(x),
            Some(off + 12),
            Some("98"),
            "2026-01-06T11:00:00Z",
        )
        .await;
        let (s, ept2) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{pt_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{ept2}");
        // (pf1→pf3) 相距 120 分钟 > 60 分钟窗口；(pf1→pf2) 仍命中；无 [M→X] 之外新路径。
        let paths: Vec<Value> = ept2["data"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["subjectPath"].clone())
            .collect();
        assert!(
            paths
                .iter()
                .all(|p| p == &json!([m.to_string(), x.to_string()])),
            "超窗事实对不命中: {ept2}"
        );

        // 边界：金额比例不足（0.99 → 95 < 99）⇒ 零命中。
        let (s, pt2) = create_config(
            &pool,
            user,
            json!({"kind": "rapid-pass-through", "params": {"windowMinutes": 60, "amountRatio": "0.99"}}),
        )
        .await;
        assert_eq!(s, 200);
        let pt2_id = pt2["data"]["id"].as_str().unwrap().to_string();
        let (s, ept3) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{pt2_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{ept3}");
        assert!(
            ept3["data"]["findings"].as_array().unwrap().is_empty(),
            "金额比例不足 ⇒ 不命中: {ept3}"
        );
    });
}

#[tokio::test]
async fn circular_return_exposes_full_path_start_equals_end() {
    with_run!(pool, base, async {
        let user = 1i64;
        setup_ngac(&pool).await;
        let off = base + 10_000; // 金额标量 id 落在 purge 段界内（评审 Fix 2）

        // 回流：B 于 10:00 收 200；A 于次日 11:00 收 190（比例 0.9，窗口 2 天）。
        let a = base + 112;
        let b = base + 113;
        let cf1 = base + 12;
        let cf2 = base + 13;
        insert_fact(
            &pool,
            cf1,
            &format!("T6-CR-{cf1}"),
            Some("20260110"),
            Some(base + 42),
            Some(b),
            Some(off + 12),
            Some("200"),
            "2026-01-10T10:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            cf2,
            &format!("T6-CR-{cf2}"),
            Some("20260111"),
            Some(base + 43),
            Some(a),
            Some(off + 13),
            Some("190"),
            "2026-01-11T11:00:00Z",
        )
        .await;

        let (s, cr) = create_config(
            &pool,
            user,
            json!({"kind": "circular-return", "params": {"windowDays": 2, "amountRatio": "0.9"}}),
        )
        .await;
        assert_eq!(s, 200, "{cr}");
        let cr_id = cr["data"]["id"].as_str().unwrap().to_string();

        let (s, ecr) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cr_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{ecr}");
        let cr_findings = ecr["data"]["findings"].as_array().unwrap();
        assert_eq!(cr_findings.len(), 1, "回流一对命中: {ecr}");
        let crf = &cr_findings[0];
        assert_eq!(
            crf["subjectPath"],
            json!([a.to_string(), b.to_string(), a.to_string()]),
            "回流完整路径 [A, B, A]（起点=终点）"
        );
        assert_eq!(
            crf["inputFactIds"],
            json!([cf1.to_string(), cf2.to_string()])
        );
        assert_eq!(crf["amounts"], json!(["200", "190"]));
        assert_eq!(
            crf["elapsedSeconds"],
            json!(90_000),
            "耗时秒（10:00→次日 11:00）"
        );

        // 边界：金额比例恰好等于阈值（180 = 200*0.9）⇒ 命中（≥ 语义）。
        let cf3 = base + 14;
        insert_fact(
            &pool,
            cf3,
            &format!("T6-CR-{cf3}"),
            Some("20260112"),
            Some(base + 44),
            Some(b),
            Some(off + 14),
            Some("200"),
            "2026-01-12T10:00:00Z",
        )
        .await;
        let cf4 = base + 15;
        insert_fact(
            &pool,
            cf4,
            &format!("T6-CR-{cf4}"),
            Some("20260113"),
            Some(base + 45),
            Some(a),
            Some(off + 15),
            Some("180"),
            "2026-01-13T10:00:00Z",
        )
        .await;
        let (s, ecr2) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cr_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{ecr2}");
        let exact = ecr2["data"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["inputFactIds"] == json!([cf3.to_string(), cf4.to_string()]));
        assert!(exact, "180 = 200*0.9 ⇒ 恰好命中（≥ 边界）: {ecr2}");

        // 边界：超时间窗（第 4 天）⇒ 不命中。
        let cf5 = base + 16;
        insert_fact(
            &pool,
            cf5,
            &format!("T6-CR-{cf5}"),
            Some("20260120"),
            Some(base + 47),
            Some(a),
            Some(off + 16),
            Some("190"),
            "2026-01-20T10:00:00Z",
        )
        .await;
        let (s, ecr3) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cr_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{ecr3}");
        let over_window = ecr3["data"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| {
                f["inputFactIds"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(cf5.to_string()))
            });
        assert!(!over_window, "超窗回流不命中: {ecr3}");
    });
}

// ── 4) 跨文档矛盾：双方片段 + 差异值 ────────────────────────────────────────

#[tokio::test]
async fn cross_document_contradiction_links_both_fragments() {
    with_run!(pool, base, async {
        let user = 1i64;
        setup_ngac(&pool).await;
        let off = base + 10_000; // 金额标量 id 落在 purge 段界内（评审 Fix 2）

        // 同一业务事实（同 code）两个版本，来自不同原件：
        // v1 = 金额 100 / 主体 S1 / 原件 A1（候选 → 运行 R1 → 原件 A1，片段 F1）
        // v2 = 金额 250 / 主体 S2 / 原件 A2（候选 → 运行 R2 → 原件 A2，片段 F2）
        let code = format!("T6-CD-{base}");
        let s1 = base + 120;
        let s2 = base + 121;
        let v1 = base + 20;
        let v2 = base + 21;
        let frag1 = base + 22;
        let frag2 = base + 23;
        let run1 = base + 24;
        let run2 = base + 25;
        let art1 = base + 26;
        let art2 = base + 27;
        insert_artifact(&pool, art1).await;
        insert_artifact(&pool, art2).await;
        insert_run(&pool, run1, art1).await;
        insert_run(&pool, run2, art2).await;
        insert_fragment(&pool, frag1).await;
        insert_fragment(&pool, frag2).await;
        insert_fact(
            &pool,
            v1,
            &code,
            Some("20260106"),
            Some(base + 46),
            Some(s1),
            Some(off + 20),
            Some("100"),
            "2026-01-06T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            v2,
            &code,
            Some("20260106"),
            Some(base + 47),
            Some(s2),
            Some(off + 21),
            Some("250"),
            "2026-01-06T09:00:00Z",
        )
        .await;
        insert_candidate(&pool, base + 28, run1, v1, &[frag1]).await;
        insert_candidate(&pool, base + 29, run2, v2, &[frag2]).await;

        let (s, cfg) = create_config(
            &pool,
            user,
            json!({"kind": "cross-document-contradiction", "params": {"amountTolerance": "0", "compareSubject": true, "compareTime": true}}),
        )
        .await;
        assert_eq!(s, 200, "{cfg}");
        let cfg_id = cfg["data"]["id"].as_str().unwrap().to_string();
        let (s, eval) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval}");
        let findings = eval["data"]["findings"].as_array().unwrap();
        assert_eq!(
            findings.len(),
            1,
            "同 code 跨原件版本对 ⇒ 一条矛盾发现: {eval}"
        );
        let cdf = &findings[0];
        // 双方片段（string 承载；双方都可见）。
        let frag_ids: Vec<&str> = cdf["fragmentIds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(
            frag_ids.contains(&frag1.to_string().as_str()),
            "v1 片段在列: {cdf}"
        );
        assert!(
            frag_ids.contains(&frag2.to_string().as_str()),
            "v2 片段在列"
        );
        let fact_ids: Vec<&str> = cdf["inputFactIds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            fact_ids,
            vec![v1.to_string().as_str(), v2.to_string().as_str()],
            "双方事实按版本序"
        );
        // 差异原值/真值：金额 100 → 250、主体 S1 → S2。
        let diffs = cdf["differences"].as_array().expect("差异清单");
        assert!(
            diffs.iter().any(|d| d["field"] == "amount"
                && d["oldValue"] == json!("100")
                && d["newValue"] == json!("250")),
            "金额差异（原值→真值）: {cdf}"
        );
        assert!(diffs.iter().any(|d| d["field"] == "subject"), "主体差异");
        assert!(
            cdf["reason"].as_str().unwrap().contains(&code),
            "理由指明同一业务事实 code"
        );

        // 同原件（run→artifact 相同）⇒ 不算跨文档，零发现。
        let code2 = format!("T6-CD2-{base}");
        let v3 = base + 30;
        let v4 = base + 31;
        insert_fact(
            &pool,
            v3,
            &code2,
            Some("20260106"),
            Some(base + 48),
            Some(s1),
            Some(off + 22),
            Some("100"),
            "2026-01-06T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            v4,
            &code2,
            Some("20260106"),
            Some(base + 49),
            Some(s1),
            Some(off + 23),
            Some("300"),
            "2026-01-06T09:00:00Z",
        )
        .await;
        insert_candidate(&pool, base + 32, run1, v3, &[frag1]).await;
        insert_candidate(&pool, base + 33, run1, v4, &[frag1]).await; // 同一原件
        let (s, eval2) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval2}");
        let same_doc = eval2["data"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| {
                f["inputFactIds"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|i| i == &json!(v3.to_string()))
            });
        assert!(
            !same_doc,
            "同原件版本差异 ≠ 跨文档矛盾（v1 规约：材料间差异）: {eval2}"
        );

        // 来源链不可解析（候选/原件不可见）⇒ 不推断跨文档，也不计入发现。
        let code3 = format!("T6-CD3-{base}");
        let v5 = base + 34;
        let v6 = base + 35;
        insert_fact(
            &pool,
            v5,
            &code3,
            Some("20260106"),
            Some(base + 50),
            Some(s1),
            Some(off + 24),
            Some("100"),
            "2026-01-06T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            v6,
            &code3,
            Some("20260106"),
            Some(base + 51),
            Some(s1),
            Some(off + 25),
            Some("400"),
            "2026-01-06T09:00:00Z",
        )
        .await;
        // 无候选（无来源链）。
        let (s, eval3) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval3}");
        let unproven = eval3["data"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| {
                f["inputFactIds"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|i| i == &json!(v5.to_string()))
            });
        assert!(
            !unproven,
            "来源链缺失 ⇒ 无法证明跨文档，MUST NOT 生成发现（不推断）: {eval3}"
        );
        // 显式声明不可判定面（不静默）。
        let unavailable = eval3["data"]["unavailable"].as_array().unwrap();
        assert!(!unavailable.is_empty(), "跨文档不可判定面显式声明: {eval3}");
    });
}

// ── 5) 不可见输入 ⇒ 输入不完整（Review Focus 4）─────────────────────────────

#[tokio::test]
async fn invisible_or_missing_inputs_yield_incomplete_never_hidden_inference() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let off = base + 10_000; // 金额标量 id 落在 purge 段界内（评审 Fix 2）

        // 非 admin 用户：仅对 S1 的两笔有行级读权（S2 的分拆模式不可见）。
        let user: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl_auth.auth_users (id, username, created_at, updated_at)
               VALUES (isahl.gen_next_zuid(), $1, NOW(), NOW()) RETURNING id"#,
        )
        .bind(format!("{UA_PREFIX}inv-{base}"))
        .fetch_one(&pool)
        .await
        .expect("建非 admin 测试用户");
        let ua = setup_investigator(
            &pool,
            user,
            &["exchange_events", "risk_rules", "risk_findings"],
        )
        .await;
        // evaluate 写集 = 建发现行（集合级 create；先授权再产生状态）。
        common::ngac_grants::grant_rights(&pool, "risk_findings", 0, &ua, &["create"])
            .await
            .expect("授予发现集合 create");

        let (s, cfg) = create_config(
            &pool,
            1,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 2}}),
        )
        .await;
        assert_eq!(s, 200, "{cfg}");
        let cfg_id = cfg["data"]["id"].as_str().unwrap().to_string();
        // 配置行行级读权（调查员被授予可运行该规则；行 OA 已由创建路径注册）。
        common::ngac_grants::grant_rights(
            &pool,
            "risk_rules",
            cfg_id.parse::<i64>().unwrap(),
            &ua,
            &["read"],
        )
        .await
        .expect("授予配置行读");

        // 场景 A：可见集为空（该用户无任何事实授权）⇒ incomplete、零发现、零隐藏计数。
        let (s, eval) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval}");
        assert_eq!(
            eval["data"]["inputStatus"], "incomplete",
            "可见集为空 ⇒ 输入不完整: {eval}"
        );
        assert_eq!(eval["data"]["findings"].as_array().unwrap().len(), 0);
        let raw = serde_json::to_string(&eval).unwrap();
        assert!(!raw.contains("hidden"), "响应不出现隐藏计数语义: {raw}");

        // 场景 B：S1 可见两笔（命中）；S2 三笔分拆模式不可见 ⇒ 结果只含 S1 命中，
        // 不泄露 S2 模式的存在（数量/主体一概不出现）。
        let s1 = base + 130;
        let s2 = base + 131;
        let vf1 = base + 40;
        let vf2 = base + 41;
        insert_fact(
            &pool,
            vf1,
            &format!("T6-V-{vf1}"),
            Some("20260107"),
            Some(base + 52),
            Some(s1),
            Some(off + 30),
            Some("90"),
            "2026-01-07T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            vf2,
            &format!("T6-V-{vf2}"),
            Some("20260108"),
            Some(base + 53),
            Some(s1),
            Some(off + 31),
            Some("90"),
            "2026-01-08T09:00:00Z",
        )
        .await;
        let hf1 = base + 42;
        let hf2 = base + 43;
        let hf3 = base + 44;
        insert_fact(
            &pool,
            hf1,
            &format!("T6-H-{hf1}"),
            Some("20260107"),
            Some(base + 54),
            Some(s2),
            Some(off + 32),
            Some("95"),
            "2026-01-07T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            hf2,
            &format!("T6-H-{hf2}"),
            Some("20260108"),
            Some(base + 55),
            Some(s2),
            Some(off + 33),
            Some("95"),
            "2026-01-08T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            hf3,
            &format!("T6-H-{hf3}"),
            Some("20260109"),
            Some(base + 56),
            Some(s2),
            Some(off + 34),
            Some("95"),
            "2026-01-09T09:00:00Z",
        )
        .await;
        make_fact_visible(&pool, &ua, vf1).await;
        make_fact_visible(&pool, &ua, vf2).await;

        let (s, eval2) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval2}");
        let dto = &eval2["data"];
        assert_eq!(
            dto["inputStatus"], "complete",
            "可见子集齐备 ⇒ complete: {eval2}"
        );
        let findings = dto["findings"].as_array().unwrap();
        assert_eq!(findings.len(), 1, "只有可见 S1 命中");
        assert_eq!(findings[0]["subjectPath"], json!([s1.to_string()]));
        let raw2 = serde_json::to_string(&eval2).unwrap();
        assert!(
            !raw2.contains(&s2.to_string()),
            "不可见主体 id 不出现: {raw2}"
        );
        assert!(
            !raw2.contains(&hf1.to_string()),
            "不可见事实 id 不出现: {raw2}"
        );

        // 场景 C：输入可见但缺金额锚（真值缺失）⇒ 规则不可用 ⇒ incomplete（数据缺口可见，
        // 但不以「缺候选/缺记录」推断风险不存在）。配置以 subjectScope 收窄到缺口主体，
        // 与场景 B 的齐备主体隔离（互不扰动）。
        let s4 = base + 132;
        let (s, cfg2) = create_config(
            &pool,
            1,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 2, "subjectScope": [s4.to_string()]}}),
        )
        .await;
        assert_eq!(s, 200);
        let cfg2_id = cfg2["data"]["id"].as_str().unwrap().to_string();
        common::ngac_grants::grant_rights(
            &pool,
            "risk_rules",
            cfg2_id.parse::<i64>().unwrap(),
            &ua,
            &["read"],
        )
        .await
        .expect("授予配置行读");
        let g1 = base + 45;
        let g2 = base + 46;
        insert_fact(
            &pool,
            g1,
            &format!("T6-G-{g1}"),
            Some("20260107"),
            Some(base + 57),
            Some(s4),
            None,
            None,
            "2026-01-07T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            g2,
            &format!("T6-G-{g2}"),
            Some("20260108"),
            Some(base + 58),
            Some(s4),
            None,
            None,
            "2026-01-08T09:00:00Z",
        )
        .await;
        make_fact_visible(&pool, &ua, g1).await;
        make_fact_visible(&pool, &ua, g2).await;
        let (s, eval3) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg2_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval3}");
        assert_eq!(
            eval3["data"]["inputStatus"], "incomplete",
            "金额真值缺失 ⇒ 输入不完整（显示，而非零风险）: {eval3}"
        );
        assert_eq!(eval3["data"]["findings"].as_array().unwrap().len(), 0);
        // 缺口事实对调用者可见 ⇒ 计数可见披露（evaluatedFactCount = 可见行数；隐藏计数不存在）。
        assert_eq!(
            eval3["data"]["evaluatedFactCount"],
            json!(2),
            "可见缺口事实计数"
        );
    });
}

// ── 6) 字段载体 + 初始状态桥 + 不进入 canonical 读径 ────────────────────────

#[tokio::test]
async fn finding_rows_carry_model_carriers_and_stay_out_of_canonical_reads() {
    with_run!(pool, base, async {
        let user = 1i64;
        setup_ngac(&pool).await;
        let off = base + 10_000; // 金额标量 id 落在 purge 段界内（评审 Fix 2）

        // 字典夹具行（段内 id；生产行由 Task 7 种子供给）。
        let cate_id = base + 60;
        let sev_id = base + 61;
        let status_id = base + 62;
        insert_dict_row(&pool, "cate", cate_id, "risk-amount-splitting", "金额分拆").await;
        insert_dict_row(&pool, "severity", sev_id, "t6-sev", "测试严重度").await;
        insert_dict_row(&pool, "status", status_id, "risk-new", "新发现").await;

        let s1 = base + 140;
        let kf1 = base + 50;
        let kf2 = base + 51;
        insert_fact(
            &pool,
            kf1,
            &format!("T6-K-{kf1}"),
            Some("20260107"),
            Some(base + 59),
            Some(s1),
            Some(off + 40),
            Some("90"),
            "2026-01-07T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            kf2,
            &format!("T6-K-{kf2}"),
            Some("20260108"),
            Some(base + 60),
            Some(s1),
            Some(off + 41),
            Some("90"),
            "2026-01-08T09:00:00Z",
        )
        .await;

        let (s, cfg) = create_config(
            &pool,
            user,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 2}, "severityCode": "t6-sev"}),
        )
        .await;
        assert_eq!(s, 200, "{cfg}");
        let cfg_id = cfg["data"]["id"].as_str().unwrap().to_string();
        let (s, eval) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval}");
        let f = &eval["data"]["findings"][0];
        let fid: i64 = f["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(f["severityCode"], "t6-sev");
        assert_eq!(
            f["severityId"],
            json!(sev_id.to_string()),
            "严重度解析到字典行（string 承载）"
        );
        assert_eq!(f["severityResolved"], json!(true));
        assert_eq!(
            f["categoryResolved"],
            json!(true),
            "类别行已供给 ⇒ 解析成功"
        );
        assert_eq!(
            f["status"],
            json!("risk-new"),
            "初始状态（Task 6 只落新发现）"
        );
        assert_eq!(f["statusResolved"], json!(true));

        // DB 落点：zc_id_even-issue 行；lk_severity / ck_category / timeline / comments 载体。
        let row: FindingRow = sqlx::query_as(
            r#"SELECT lk_severity, ck_category, timeline, comments, notice, dk_scene, dk_factor, dk_function
                 FROM isahl."zc_id_even-issue" WHERE id = $1 AND deleted_at IS NULL"#,
        )
        .bind(fid)
        .fetch_one(&pool)
        .await
        .expect("读 finding 行");
        assert_eq!(
            row.0,
            Some(sev_id),
            "lk_severity → zc_id_leve-severity 行 id"
        );
        assert_eq!(row.1, Some(cate_id), "ck_category → zc_id_cate-issue 行 id");
        let timeline = &row.2;
        assert!(
            timeline.is_object(),
            "timeline 为对象（canonical 判据要求数组 ⇒ 风险行永不满足）: {timeline}"
        );
        assert_eq!(timeline["ruleVersion"], json!(1), "规则版本入 timeline");
        assert_eq!(
            timeline["params"]["amountThreshold"],
            json!("100"),
            "参数入 timeline"
        );
        assert_eq!(
            timeline["inputFactIds"],
            json!([kf1.to_string(), kf2.to_string()]),
            "输入事实入 timeline（string 承载）"
        );
        assert!(
            row.3.as_ref().unwrap().contains("阈值"),
            "comments 人读理由"
        );
        // 坐标 = TX/FHC/↓_FF（静态三元组，与 canonical ↓_EP 分区）。
        let scene: Option<String> = sqlx::query_scalar(
            r#"SELECT s.code FROM isahl."zc_id_even-issue" e JOIN isahl.zc_id_scene s ON s.id = e.dk_scene WHERE e.id = $1"#,
        )
        .bind(fid)
        .fetch_one(&pool)
        .await
        .expect("读 scene 码");
        assert_eq!(scene.as_deref(), Some("TX"));
        let function: Option<String> = sqlx::query_scalar(
            r#"SELECT f.code FROM isahl."zc_id_even-issue" e JOIN isahl.zc_id_function f ON f.id = e.dk_function WHERE e.id = $1"#,
        )
        .bind(fid)
        .fetch_one(&pool)
        .await
        .expect("读 function 码");
        assert_eq!(
            function.as_deref(),
            Some("↓_FF"),
            "风险核查坐标（非 canonical ↓_EP）"
        );

        // 不进入 canonical 读径：单源谓词（TX/FHC/↓_EP + timeline 数组）对 finding 行判否。
        use alioth_service_exchange_ingest::canonical_exchange_row_filter;
        let canonical_hits: i64 = sqlx::query_scalar(concat!(
            r#"SELECT COUNT(*) FROM isahl.zc_id_event e WHERE e.id = $1 AND "#,
            canonical_exchange_row_filter!()
        ))
        .bind(fid)
        .fetch_one(&pool)
        .await
        .expect("canonical 谓词复核");
        assert_eq!(canonical_hits, 0, "风险行 MUST NOT 满足 canonical 交易谓词");

        // 初始状态桥：zc_id_lifecycle_r_primary-status → risk-new（stus-event 字典族）。
        let bridge_code: Option<String> = sqlx::query_scalar(
            r#"SELECT st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps
                 JOIN isahl."zc_id_stus-event" st ON st.id = ps.ref_right AND st.deleted_at IS NULL
                WHERE ps.ref_left = $1 AND ps.deleted_at IS NULL"#,
        )
        .bind(fid)
        .fetch_one(&pool)
        .await
        .expect("读初始状态桥");
        assert_eq!(
            bridge_code.as_deref(),
            Some("risk-new"),
            "初始状态 = 新发现（主状态桥唯一写径）"
        );

        // 幂等种子行不受影响（字典行只读供给；种子行 id 在段界外）。
        let seeded: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_leve-severity" WHERE id >= $1 AND id < $2"#,
        )
        .bind(base)
        .bind(base + SEGMENT)
        .fetch_one(&pool)
        .await
        .expect("统计段内字典行");
        assert_eq!(seeded, 1, "只清本 run 段（种子行在段界外不受影响）");
    });
}

/// 字典行未供给 ⇒ 显式降级（不伪造 severity/category/status）。
#[tokio::test]
async fn missing_dictionary_rows_degrade_visibly() {
    with_run!(pool, base, async {
        let user = 1i64;
        setup_ngac(&pool).await;
        let off = base + 10_000; // 金额标量 id 落在 purge 段界内（评审 Fix 2）
                                 // 生命周期行置为未供给（种子套件会供给 `risk-new`，本用例自行软删）。
        hide_status_row(&pool, "risk-new").await;

        let s1 = base + 150;
        let df1 = base + 70;
        let df2 = base + 71;
        insert_fact(
            &pool,
            df1,
            &format!("T6-D-{df1}"),
            Some("20260107"),
            Some(base + 72),
            Some(s1),
            Some(off + 50),
            Some("90"),
            "2026-01-07T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            df2,
            &format!("T6-D-{df2}"),
            Some("20260108"),
            Some(base + 73),
            Some(s1),
            Some(off + 51),
            Some("90"),
            "2026-01-08T09:00:00Z",
        )
        .await;

        let (s, cfg) = create_config(
            &pool,
            user,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 2}, "severityCode": "t6-absent-sev"}),
        )
        .await;
        assert_eq!(s, 200);
        let cfg_id = cfg["data"]["id"].as_str().unwrap().to_string();
        let (s, eval) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval}");
        let f = &eval["data"]["findings"][0];
        assert_eq!(f["severityCode"], "t6-absent-sev", "配置严重度码仍声明");
        assert_eq!(
            f["severityId"],
            Value::Null,
            "字典行缺失 ⇒ lk_severity 落空"
        );
        assert_eq!(f["severityResolved"], json!(false));
        assert_eq!(
            f["categoryResolved"],
            json!(false),
            "类别行缺失 ⇒ ck_category 落空"
        );
        assert_eq!(f["status"], Value::Null, "生命周期行缺失 ⇒ 桥跳过");
        assert_eq!(f["statusResolved"], json!(false));
        let degrade = eval["data"]["degrade"].as_array().unwrap();
        assert!(
            degrade.len() >= 3,
            "三类降级显式可见（severity/category/status）: {eval}"
        );

        // DB 落点：载体列全空，行仍在（降级不丢发现）。
        let fid: i64 = f["id"].as_str().unwrap().parse().unwrap();
        let row: (Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
            r#"SELECT lk_severity, ck_category, (SELECT COUNT(*) FROM isahl."zc_id_lifecycle_r_primary-status" ps WHERE ps.ref_left = e.id AND ps.deleted_at IS NULL)
                 FROM isahl."zc_id_even-issue" e WHERE e.id = $1 AND deleted_at IS NULL"#,
        )
        .bind(fid)
        .fetch_one(&pool)
        .await
        .expect("读降级 finding 行");
        assert_eq!(row.0, None, "lk_severity NULL（真实降级）");
        assert_eq!(row.1, None, "ck_category NULL（真实降级）");
        assert_eq!(row.2, Some(0), "状态桥零写入（跳过而非伪造）");
    });
}

// ── 7) 列表 + 派生 DTO（置信度 / 证据强度 / 输入完整性）─────────────────────

#[tokio::test]
async fn list_risk_findings_derives_confidence_and_evidence_strength() {
    with_run!(pool, base, async {
        let user = 1i64;
        setup_ngac(&pool).await;
        let off = base + 10_000; // 金额标量 id 落在 purge 段界内（评审 Fix 2）

        // 金额分拆（无来源链 ⇒ evidence weak；锚齐备 ⇒ confidence 1.0）。
        let s1 = base + 160;
        let lf1 = base + 80;
        let lf2 = base + 81;
        insert_fact(
            &pool,
            lf1,
            &format!("T6-L-{lf1}"),
            Some("20260107"),
            Some(base + 82),
            Some(s1),
            Some(off + 60),
            Some("90"),
            "2026-01-07T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            lf2,
            &format!("T6-L-{lf2}"),
            Some("20260108"),
            Some(base + 83),
            Some(s1),
            Some(off + 61),
            Some("90"),
            "2026-01-08T09:00:00Z",
        )
        .await;
        let (s, cfg) = create_config(
            &pool,
            user,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 2}}),
        )
        .await;
        assert_eq!(s, 200);
        let cfg_id = cfg["data"]["id"].as_str().unwrap().to_string();
        let (s, eval) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval}");
        assert_eq!(
            eval["data"]["findings"][0]["confidence"],
            json!(1.0),
            "锚齐备 ⇒ 推导置信度 1.0"
        );
        assert_eq!(
            eval["data"]["findings"][0]["evidenceStrength"], "weak",
            "无来源链 ⇒ 证据强度 weak（派生 DTO，非存储列）"
        );

        // 跨文档矛盾（双方片段可见 ⇒ evidence strong）。
        let code = format!("T6-CDL-{base}");
        let v1 = base + 90;
        let v2 = base + 91;
        let frag1 = base + 92;
        let frag2 = base + 93;
        let run1 = base + 94;
        let run2 = base + 95;
        let art1 = base + 96;
        let art2 = base + 97;
        insert_artifact(&pool, art1).await;
        insert_artifact(&pool, art2).await;
        insert_run(&pool, run1, art1).await;
        insert_run(&pool, run2, art2).await;
        insert_fragment(&pool, frag1).await;
        insert_fragment(&pool, frag2).await;
        insert_fact(
            &pool,
            v1,
            &code,
            Some("20260106"),
            Some(base + 84),
            Some(base + 170),
            Some(off + 62),
            Some("100"),
            "2026-01-06T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            v2,
            &code,
            Some("20260106"),
            Some(base + 85),
            Some(base + 171),
            Some(off + 63),
            Some("250"),
            "2026-01-06T09:00:00Z",
        )
        .await;
        insert_candidate(&pool, base + 98, run1, v1, &[frag1]).await;
        insert_candidate(&pool, base + 99, run2, v2, &[frag2]).await;
        let (s, cfg2) = create_config(
            &pool,
            user,
            json!({"kind": "cross-document-contradiction", "params": {"amountTolerance": "0", "compareSubject": true, "compareTime": true}}),
        )
        .await;
        assert_eq!(s, 200);
        let cfg2_id = cfg2["data"]["id"].as_str().unwrap().to_string();
        let (s, eval2) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg2_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval2}");
        assert_eq!(
            eval2["data"]["findings"][0]["evidenceStrength"], "strong",
            "双方片段可见 ⇒ strong"
        );

        // 列表：分页信封 + 派生字段 + ID 字符串；kind 过滤。
        let (s, list) = call(
            &pool,
            user,
            Method::GET,
            "/service/investigation-case/risk-findings?kind=amount-splitting",
            None,
        )
        .await;
        assert_eq!(s, 200, "{list}");
        let items = list["data"]["items"].as_array().expect("data.items");
        assert!(!items.is_empty(), "分拆发现出现在列表: {list}");
        let total = list["data"]["total"].as_i64().unwrap();
        assert!(total >= items.len() as i64);
        for item in items {
            assert!(item["id"].is_string(), "id 字符串承载");
            assert!(item["confidence"].is_number(), "置信度派生 DTO");
            assert!(
                ["strong", "partial", "weak"].contains(&item["evidenceStrength"].as_str().unwrap()),
                "证据强度枚举"
            );
            assert!(item["inputStatus"].is_string(), "输入完整性标注");
        }
        assert!(
            items.iter().all(|i| i["kind"] == "amount-splitting"),
            "kind 过滤生效"
        );

        // 输入事实不再可见 ⇒ 列表项标 incomplete（不披露隐藏计数）。
        let non_admin: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl_auth.auth_users (id, username, created_at, updated_at)
               VALUES (isahl.gen_next_zuid(), $1, NOW(), NOW()) RETURNING id"#,
        )
        .bind(format!("{UA_PREFIX}list-{base}"))
        .fetch_one(&pool)
        .await
        .expect("建无权用户");
        let ua = setup_investigator(&pool, non_admin, &["risk_findings"]).await;
        common::ngac_grants::grant_rights(&pool, "risk_findings", 0, &ua, &["read"])
            .await
            .expect("发现集合读（事实行不可见）");
        // 分拆发现行的行级可见性（OA + 行读；生产由创建者派生授权承担，此处显式授予他人）。
        let split_finding: i64 = eval["data"]["findings"][0]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        common::ngac_grants::ensure_resource_oa(
            &pool,
            &common::ngac_grants::ResourceOaSpec {
                o_name: format!("{UA_PREFIX}finding-{split_finding}"),
                resource_type: "risk_findings",
                resource_id: split_finding,
                resource_identifier: Some("risk_findings"),
                created_by: Some(1),
                policy_class_name: Some("default"),
            },
        )
        .await
        .expect("注册发现行 OA");
        common::ngac_grants::grant_rights(&pool, "risk_findings", split_finding, &ua, &["read"])
            .await
            .expect("授予发现行读");
        let (s, list2) = call(
            &pool,
            non_admin,
            Method::GET,
            "/service/investigation-case/risk-findings?kind=amount-splitting",
            None,
        )
        .await;
        assert_eq!(s, 200, "{list2}");
        let items2 = list2["data"]["items"].as_array().unwrap();
        assert_eq!(items2.len(), 1, "发现行本身可见（risk_findings 授权）");
        assert_eq!(
            items2[0]["inputStatus"], "incomplete",
            "输入事实对调用者不可见 ⇒ 输入不完整"
        );
        assert_eq!(
            items2[0]["inputFactIds"],
            json!([]),
            "不可见输入事实 id 不披露: {list2}"
        );
        assert_eq!(
            items2[0]["confidence"],
            json!(0.0),
            "可见输入为零 ⇒ 置信度 0（不伪造）"
        );
    });
}

// ── 8) fail-closed：缺失配置 / 停用配置 ⇒ 4xx 早于任何写 ─────────────────────

#[tokio::test]
async fn evaluate_fails_closed_on_missing_or_disabled_config() {
    with_run!(pool, base, async {
        let user = 1i64;
        setup_ngac(&pool).await;

        let ghost = format!("{}", base + 19_000);
        let (s, err) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{ghost}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 404, "缺失配置 ⇒ 404: {err}");

        let (s, created) = create_config(
            &pool,
            user,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 3}, "enabled": false}),
        )
        .await;
        assert_eq!(s, 200, "{created}");
        assert_eq!(created["data"]["enabled"], json!(false), "停用配置可创建");
        let disabled_id = created["data"]["id"].as_str().unwrap().to_string();
        let (s, err) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{disabled_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 409, "停用配置 evaluate ⇒ 409（不产生状态）: {err}");
    });
}

// ── Fix round 1 回归（评审 Finding 1/3/4）───────────────────────────────────

/// 评审 Fix 1：悬挂金额标量引用 = 金额缺口（None），绝不以 0 填充
/// ——0 金额事实会混入 minCount/窗口，把缺口记录垫成发现。
#[tokio::test]
async fn dangling_amount_scalar_reference_becomes_gap_not_zero() {
    with_run!(pool, base, async {
        let user = 1i64;
        setup_ngac(&pool).await;
        // 前次 panic 可能跳过 purge：先清本测试专用事实前缀，保证可重入。
        sqlx::query(r#"DELETE FROM isahl."zc_id_even-log" WHERE code LIKE 'T6-%'"#)
            .execute(&pool)
            .await
            .expect("清理本 suite 事实前缀");

        // 主体 s6：两笔真实（90/90）+ 一笔悬挂标量（真值行物理删除）。
        let s6 = base + 190;
        let ga = base + 120;
        let gb = base + 121;
        let gc = base + 122;
        let off = base + 10_000;
        insert_fact(
            &pool,
            ga,
            &format!("T6-DG-{ga}"),
            Some("20260107"),
            Some(base + 121),
            Some(s6),
            Some(off + 1),
            Some("90"),
            "2026-01-07T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            gb,
            &format!("T6-DG-{gb}"),
            Some("20260108"),
            Some(base + 122),
            Some(s6),
            Some(off + 2),
            Some("90"),
            "2026-01-08T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            gc,
            &format!("T6-DG-{gc}"),
            Some("20260109"),
            Some(base + 123),
            Some(s6),
            Some(off + 3),
            Some("90"),
            "2026-01-09T09:00:00Z",
        )
        .await;
        // 真值行悬挂（物理删除；purge 段界随后兜底）。
        sqlx::query(r#"DELETE FROM isahl."zc_id_scal-amount" WHERE id = $1"#)
            .bind(off + 3)
            .execute(&pool)
            .await
            .expect("删除悬挂标量真值行");

        let (s, cfg) = create_config(
            &pool,
            user,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 2}}),
        )
        .await;
        assert_eq!(s, 200, "{cfg}");
        let cfg_id = cfg["data"]["id"].as_str().unwrap().to_string();
        let (s, eval) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval}");
        let findings = eval["data"]["findings"].as_array().unwrap();
        assert_eq!(findings.len(), 1, "仅 s6 命中: {eval}");
        let ids: Vec<&str> = findings[0]["inputFactIds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec![ga.to_string().as_str(), gb.to_string().as_str()],
            "悬挂标量事实 MUST 以缺口排除（不得以 0 垫入窗口/minCount）: {eval}"
        );
        // 缺口事实对调用者可见 ⇒ 原始可见计数仍披露（可见计数≠隐藏计数）。
        // 共享 alioth_test 可能残留同 suite 的可见事实，故断言披露下界而非绝对空库值。
        let evaluated = eval["data"]["evaluatedFactCount"]
            .as_u64()
            .expect("evaluatedFactCount 为数值");
        assert!(
            evaluated >= 3,
            "可见事实计数不得少于本测试的 3 条: {evaluated} {eval}"
        );

        // 孤立缺口对：整组事实全部悬挂 ⇒ 输入不完整（而非「无风险」）。
        let s7 = base + 191;
        let ha = base + 124;
        let hb = base + 125;
        insert_fact(
            &pool,
            ha,
            &format!("T6-DG2-{ha}"),
            Some("20260107"),
            Some(base + 124),
            Some(s7),
            Some(off + 4),
            Some("95"),
            "2026-01-07T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            hb,
            &format!("T6-DG2-{hb}"),
            Some("20260108"),
            Some(base + 125),
            Some(s7),
            Some(off + 5),
            Some("95"),
            "2026-01-08T09:00:00Z",
        )
        .await;
        sqlx::query(r#"DELETE FROM isahl."zc_id_scal-amount" WHERE id = ANY($1)"#)
            .bind(vec![off + 4, off + 5])
            .execute(&pool)
            .await
            .expect("删除孤立缺口对标量真值行");
        let (s, cfg2) = create_config(
            &pool,
            user,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 2, "subjectScope": [s7.to_string()]}}),
        )
        .await;
        assert_eq!(s, 200);
        let cfg2_id = cfg2["data"]["id"].as_str().unwrap().to_string();
        let (s, eval2) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg2_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval2}");
        assert_eq!(
            eval2["data"]["inputStatus"], "incomplete",
            "全部金额真值悬挂 ⇒ 输入不完整（不以缺失推断无风险）: {eval2}"
        );
        assert_eq!(eval2["data"]["findings"].as_array().unwrap().len(), 0);
    });
}

/// 评审 Fix 3：时间窗在 `at` 上度量（与过手同构）——日期缺口/日期与 `at` 非单调的
/// 中间事实不得提前截断扫描、吞掉其后真实配对；日期缺失事实照常参与。
#[tokio::test]
async fn circular_return_scan_survives_date_gaps_and_non_monotonic_dates() {
    with_run!(pool, base, async {
        let user = 1i64;
        setup_ngac(&pool).await;
        let off = base + 10_000;

        // 回流真对：f1（b 收 200, date 0110, 10:00）→ f2（a 收 190, **date 缺失**, 11:00）。
        // 中间插一条 date 远未来（20261231）的事实（主体同 f1 + 大额 ⇒ 与两侧自然不成对，
        // 纯为扫描截断探针）——旧实现（date 窗 break）在此截断扫描、f2 被吞；
        // 新实现以 `at` 窗口扫描 ⇒ 不受扰动。
        let a = base + 192;
        let b = base + 193;
        let f1 = base + 126;
        let fmid = base + 127;
        let f2 = base + 128;
        insert_fact(
            &pool,
            f1,
            &format!("T6-CG-{f1}"),
            Some("20260110"),
            Some(base + 126),
            Some(b),
            Some(off + 10),
            Some("200"),
            "2026-01-10T10:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            fmid,
            &format!("T6-CG-{fmid}"),
            Some("20261231"),
            Some(base + 127),
            Some(b),
            Some(off + 11),
            Some("1000"),
            "2026-01-10T10:30:00Z",
        )
        .await;
        // date-less 夹具：insert_fact 不落 qk_date/标量（载体契约 date 可空）。
        {
            let step = json!({"at": "2026-01-10T11:00:00Z", "step": 1, "label": format!("T6-CG-{f2}"), "amountId": (off + 12).to_string()});
            sqlx::query(
                r#"INSERT INTO isahl."zc_id_scal-amount" (id, mark, created_at, updated_at, created_by_id)
                   VALUES ($1, $2::numeric, NOW(), NOW(), 1)"#,
            )
            .bind(off + 12)
            .bind("190")
            .execute(&pool)
            .await
            .expect("插入回流金额真值");
            sqlx::query(
                r#"INSERT INTO isahl."zc_id_even-log"
                       (id, code, notice, timeline, fk_subject,
                        dk_scene, dk_factor, dk_function, created_by_id)
                   VALUES ($1, $2, $3, $4, $5,
                           (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                           (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                           (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL),
                           1)"#,
            )
            .bind(f2)
            .bind(format!("T6-CG-{f2}"))
            .bind(format!("事实 T6-CG-{f2}"))
            .bind(json!([step]))
            .bind(a)
            .execute(&pool)
            .await
            .expect("插入 date-less 回流事实");
        }

        let (s, cfg) = create_config(
            &pool,
            user,
            json!({"kind": "circular-return", "params": {"windowDays": 2, "amountRatio": "0.9"}}),
        )
        .await;
        assert_eq!(s, 200, "{cfg}");
        let cfg_id = cfg["data"]["id"].as_str().unwrap().to_string();
        let (s, eval) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval}");
        let findings = eval["data"]["findings"].as_array().unwrap();
        assert_eq!(findings.len(), 1, "日期缺口 MUST NOT 抑制真实配对: {eval}");
        assert_eq!(
            findings[0]["inputFactIds"],
            json!([f1.to_string(), f2.to_string()]),
            "配对 = (f1, f2)；中间 date-远未来事实不参与也不截断"
        );
        assert_eq!(
            findings[0]["subjectPath"],
            json!([a.to_string(), b.to_string(), a.to_string()])
        );

        // 超窗仍不命中（at 度量：> 2 天）。
        let f3 = base + 129;
        {
            let step = json!({"at": "2026-01-13T10:00:00Z", "step": 1, "label": format!("T6-CG-{f3}"), "amountId": (off + 13).to_string()});
            sqlx::query(
                r#"INSERT INTO isahl."zc_id_scal-amount" (id, mark, created_at, updated_at, created_by_id)
                   VALUES ($1, $2::numeric, NOW(), NOW(), 1)"#,
            )
            .bind(off + 13)
            .bind("190")
            .execute(&pool)
            .await
            .expect("插入超窗金额真值");
            sqlx::query(
                r#"INSERT INTO isahl."zc_id_even-log"
                       (id, code, notice, timeline, fk_subject,
                        dk_scene, dk_factor, dk_function, created_by_id)
                   VALUES ($1, $2, $3, $4, $5,
                           (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                           (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                           (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL),
                           1)"#,
            )
            .bind(f3)
            .bind(format!("T6-CG-{f3}"))
            .bind(format!("事实 T6-CG-{f3}"))
            .bind(json!([step]))
            .bind(a)
            .execute(&pool)
            .await
            .expect("插入超窗回流事实");
        }
        let (s, eval2) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{cfg_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{eval2}");
        let over_window = eval2["data"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| {
                f["inputFactIds"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(f3.to_string()))
            });
        assert!(!over_window, "at 度量下超窗（>2 天）回流不命中: {eval2}");
    });
}

/// 评审 Fix 4：发现自带 v1 语义依据披露（semanticBasis）。
#[tokio::test]
async fn findings_disclose_v1_semantic_basis() {
    with_run!(pool, base, async {
        let user = 1i64;
        setup_ngac(&pool).await;
        let off = base + 10_000;

        // 过手对（重构路径语义）。
        let m = base + 200;
        let x = base + 201;
        let pf1 = base + 130;
        let pf2 = base + 131;
        insert_fact(
            &pool,
            pf1,
            &format!("T6-SB-{pf1}"),
            Some("20260106"),
            Some(base + 130),
            Some(m),
            Some(off + 20),
            Some("100"),
            "2026-01-06T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            pf2,
            &format!("T6-SB-{pf2}"),
            Some("20260106"),
            Some(base + 131),
            Some(x),
            Some(off + 21),
            Some("95"),
            "2026-01-06T09:20:00Z",
        )
        .await;
        let (s, pt) = create_config(
            &pool,
            user,
            json!({"kind": "rapid-pass-through", "params": {"windowMinutes": 60, "amountRatio": "0.9"}}),
        )
        .await;
        assert_eq!(s, 200, "{pt}");
        let pt_id = pt["data"]["id"].as_str().unwrap().to_string();
        let (s, ept) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{pt_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{ept}");
        assert_eq!(
            ept["data"]["findings"][0]["semanticBasis"],
            json!("reconstructed-v1"),
            "过手路径 = 收款锚交替重构（方向未建模）⇒ reconstructed-v1: {ept}"
        );

        // 分拆（确定性锚语义）。
        let s1 = base + 202;
        let sf1 = base + 132;
        let sf2 = base + 133;
        insert_fact(
            &pool,
            sf1,
            &format!("T6-SB-{sf1}"),
            Some("20260107"),
            Some(base + 132),
            Some(s1),
            Some(off + 22),
            Some("90"),
            "2026-01-07T09:00:00Z",
        )
        .await;
        insert_fact(
            &pool,
            sf2,
            &format!("T6-SB-{sf2}"),
            Some("20260108"),
            Some(base + 133),
            Some(s1),
            Some(off + 23),
            Some("90"),
            "2026-01-08T09:00:00Z",
        )
        .await;
        let (s, sp) = create_config(
            &pool,
            user,
            json!({"kind": "amount-splitting", "params": {"windowDays": 7, "amountThreshold": "100", "minCount": 2}}),
        )
        .await;
        assert_eq!(s, 200);
        let sp_id = sp["data"]["id"].as_str().unwrap().to_string();
        let (s, esp) = call(
            &pool,
            user,
            Method::POST,
            &format!("/service/investigation-case/risk-rules/{sp_id}/evaluate"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{esp}");
        assert_eq!(
            esp["data"]["findings"][0]["semanticBasis"],
            json!("anchor-deterministic-v1"),
            "分拆 = 事实锚确定性判定 ⇒ anchor-deterministic-v1: {esp}"
        );

        // 列表同样携带（timeline 存量 + kind 单源派生）。
        let (s, list) = call(
            &pool,
            user,
            Method::GET,
            "/service/investigation-case/risk-findings?kind=rapid-pass-through",
            None,
        )
        .await;
        assert_eq!(s, 200, "{list}");
        let items = list["data"]["items"].as_array().unwrap();
        assert!(!items.is_empty());
        assert_eq!(items[0]["semanticBasis"], json!("reconstructed-v1"));
    });
}
