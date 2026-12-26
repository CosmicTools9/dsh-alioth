//! 全链回放包导出：按 scenarioId 收集全链对象与时间线，落 `C4D-RPL` 行。
//!
//! SQL 字面量集中在本模块（编译期常量）；回放包的结构校验与只读视图在 [`crate::replay`]。

use common::AliothError;
use sqlx::PgPool;

use crate::models::CODE_REPLAY;
use crate::repositories::{append_even_log, relation_exists};

/// 内容哈希算法标识（写在回放包里，只读视图据此复算）。
pub const HASH_ALGORITHM: &str = "sha256(scenarioId+objects+timeline)";

/// 行级 JSON 规范化：id 语义列一律转为 JSON string。
///
/// 回放包由 SQL `to_jsonb(row)` 聚合，Rust 侧 `json!` 门禁扫不到；`ID_JSON_PRECISION`
/// 要求 `id` / `*_id(s)` / `fk_` `qk_` `sk_` `dk_` `ak_` `ck_` `tk_` `lk_` `tpl_` /
/// `ref_left` `ref_right` 经 JSON 输出恒为 string。number[] 同样逐元素转 string。
/// 其余列原样保留；后缀用于剥离系统列。
macro_rules! row_json {
    ($($suffix:literal)?) => {
        concat!(
            r#"COALESCE((
                 SELECT jsonb_object_agg(
                   key,
                   CASE
                     WHEN key ~ '^(id|ids|.*_id|.*_ids|fk_.*|qk_.*|sk_.*|dk_.*|ak_.*|ck_.*|tk_.*|lk_.*|tpl_.*|ref_left|ref_right)$' THEN
                       CASE jsonb_typeof(value)
                         WHEN 'number' THEN to_jsonb(value #>> '{}')
                         WHEN 'array' THEN COALESCE((
                           SELECT jsonb_agg(to_jsonb(elem #>> '{}'))
                           FROM jsonb_array_elements(value) elem
                         ), '[]'::jsonb)
                         ELSE value
                       END
                     ELSE value
                   END
                 )
                 FROM jsonb_each(to_jsonb(t))
               ), '{}'::jsonb)"#,
            $($suffix)?
        )
    };
}

/// 想定行（不进系统列）。
const SCENARIO_SQL: &str = concat!(
    "SELECT ",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" FROM isahl."zc_id_plan" t WHERE t.id = $1 AND t.deleted_at IS NULL AND t.code LIKE 'C4D-SCN%'"#
);
/// 目标集（读 `zc_id_prod-made` 族，含其叶表行）。
const TARGETS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_prod-made" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-TGT%' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 想定事件集。
const EVENTS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_even-log" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-EVT%' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 任务集。
const MISSIONS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_oper-action_prj" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-MSN%' AND t.meta->'c4d'->>'scenarioId' = $1"#
);
/// 交换集。
const EXCHANGES_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_even-log" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-EXC%' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 观测集。
const OBSERVATIONS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_oper-observe_prj" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-OBS%' AND t.meta->'c4d'->>'scenarioId' = $1"#
);
/// 评估决策行集（`C4D-DEC`）。
const ASSESSMENTS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_even-log" t WHERE t.deleted_at IS NULL AND t.code = 'C4D-DEC' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 领域事件集（`C4D-DEV`）。
const DOMAIN_EVENTS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_even-log" t WHERE t.deleted_at IS NULL AND t.code = 'C4D-DEV' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 情报产品集。
const INTEL_PRODUCTS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_prod-conclusion" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-INT%' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 情报来源桥（`zc_id_event_rr_prod-obj`，`C4D-SRC`；右端为事件或侦察回报行）。
const INTEL_SOURCES_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_event_rr_prod-obj" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-SRC%' AND t.ref_left IN (SELECT id FROM isahl."zc_id_prod-conclusion" WHERE deleted_at IS NULL AND code LIKE 'C4D-INT%' AND timeline->'c4d'->>'scenarioId' = $1)"#
);
/// 情报需求集（`C4D-REQ`，设计·实例行）。
const INTEL_REQUIREMENTS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_mili-observation" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-REQ%' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 侦察任务集。
const RECON_TASKS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_task-commission" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-RCN%' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 侦察回报集（`C4D-RPT`）。
const RECON_REPORTS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_even-log" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-RPT%' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 任务回执集（`C4D-RCPT`）。
const RECEIPTS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_even-log" t WHERE t.deleted_at IS NULL AND t.code = 'C4D-RCPT' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 回环评估集（`C4D-LPE`）。
const LOOP_EVALUATIONS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_even-log" t WHERE t.deleted_at IS NULL AND t.code = 'C4D-LPE' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 毁伤事件集（`zc_id_even-tar_damage`）。
const DAMAGE_EVENTS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_even-tar_damage" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-DMG%' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
/// 效果评估集（`zc_id_oper-effect_evaluate`）。
const EFFECT_EVALUATIONS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_oper-effect_evaluate" t WHERE t.deleted_at IS NULL AND t.meta->'c4d'->>'scenarioId' = $1"#
);
/// 按 id 集合取效果叶（叶表无想定列，id 来自评估行的 `meta.c4d.effectIds`）：键名、载体表、查询同序。
const EFFECT_LEAVES: [(&str, &str, &str); 4] = [
    (
        "damage",
        "zc_id_scal-oper_effect-damage",
        concat!(
            "SELECT COALESCE(jsonb_agg(",
            row_json!(),
            r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_scal-oper_effect-damage" t WHERE t.id = ANY($1::bigint[])"#
        ),
    ),
    (
        "exposure",
        "zc_id_scal-oper_effect-exposure",
        concat!(
            "SELECT COALESCE(jsonb_agg(",
            row_json!(),
            r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_scal-oper_effect-exposure" t WHERE t.id = ANY($1::bigint[])"#
        ),
    ),
    (
        "readiness",
        "zc_id_scal-oper_effect-readiness",
        concat!(
            "SELECT COALESCE(jsonb_agg(",
            row_json!(),
            r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_scal-oper_effect-readiness" t WHERE t.id = ANY($1::bigint[])"#
        ),
    ),
    (
        "suppress",
        "zc_id_scal-oper_effect-suppress",
        concat!(
            "SELECT COALESCE(jsonb_agg(",
            row_json!(),
            r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_scal-oper_effect-suppress" t WHERE t.id = ANY($1::bigint[])"#
        ),
    ),
];
/// 效果代价表与查询（id 来自评估行的 `meta.c4d.effectCostId`）。
const EFFECT_COST_TABLE: &str = "zc_id_scal-cpe";
const EFFECT_COSTS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_scal-cpe" t WHERE t.id = ANY($1::bigint[])"#
);
/// 快照行（只取本想定：载荷行带 scenarioId）。
const SNAPSHOTS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_stor-data" t WHERE t.deleted_at IS NULL AND t.code LIKE 'C4D-SNP%' AND t.id::text IN (SELECT p.timeline->'c4d'->>'snapshotId' FROM isahl."zc_id_even-log" p WHERE p.code = 'C4D-SNPP' AND p.deleted_at IS NULL AND p.timeline->'c4d'->>'scenarioId' = $1)"#
);
/// 快照载荷行（`C4D-SNPP`）。
const SNAPSHOT_PAYLOADS_SQL: &str = concat!(
    "SELECT COALESCE(jsonb_agg(",
    row_json!(
        r#" - 'ak_access_user' - 'ak_permit_user' - 'ak_benefit_user' - 'dk_scene' - 'dk_factor' - 'dk_function' - 'projection'"#
    ),
    r#" ORDER BY t.id), '[]'::jsonb) FROM isahl."zc_id_even-log" t WHERE t.deleted_at IS NULL AND t.code = 'C4D-SNPP' AND t.timeline->'c4d'->>'scenarioId' = $1"#
);
const CONTENT_HASH_SQL: &str = concat!(
    "SELECT encode(sha256(convert_to(jsonb_build_object(",
    "'scenarioId', $1::jsonb, 'objects', $2::jsonb, 'timeline', $3::jsonb)::text, 'UTF8')), 'hex')"
);

/// 单值 JSON 聚合（对象集）；`arg` 绑定 `$1::text`。
async fn agg(
    pool: &PgPool,
    sql: &'static str,
    arg: &str,
) -> Result<serde_json::Value, AliothError> {
    sqlx::query_scalar(sql)
        .bind(arg)
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)
}

/// 按 id 集合聚合（效果叶、效果代价）。
async fn agg_ids(
    pool: &PgPool,
    sql: &'static str,
    ids: &[i64],
) -> Result<serde_json::Value, AliothError> {
    sqlx::query_scalar(sql)
        .bind(ids.to_vec())
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)
}

/// 载体表缺失时返回空数组并登记：回放不因模型载体缺席而失败，也不伪造内容。
async fn agg_if_carrier(
    pool: &PgPool,
    table: &str,
    sql: &'static str,
    arg: &str,
    missing: &mut Vec<String>,
) -> Result<serde_json::Value, AliothError> {
    if !relation_exists(pool, &format!("isahl.\"{table}\"")).await? {
        missing.push(table.to_string());
        return Ok(serde_json::json!([]));
    }
    agg(pool, sql, arg).await
}

/// 按 id 集合聚合；载体表缺失时返回空数组并登记。
async fn agg_ids_if_carrier(
    pool: &PgPool,
    table: &str,
    sql: &'static str,
    ids: &[i64],
    missing: &mut Vec<String>,
) -> Result<serde_json::Value, AliothError> {
    if !relation_exists(pool, &format!("isahl.\"{table}\"")).await? {
        missing.push(table.to_string());
        return Ok(serde_json::json!([]));
    }
    agg_ids(pool, sql, ids).await
}

/// 业务发生时间：`timeline|meta . c4d . occurredAt`，其次 `observedAt`，最后行创建时间。
fn business_time(item: &serde_json::Value) -> String {
    let c4d = item
        .get("timeline")
        .or_else(|| item.get("meta"))
        .and_then(|value| value.get("c4d"));
    c4d.and_then(|value| value.get("occurredAt"))
        .or_else(|| c4d.and_then(|value| value.get("observedAt")))
        .and_then(|value| value.as_str())
        .or_else(|| item.get("created_at").and_then(|value| value.as_str()))
        .unwrap_or_default()
        .to_string()
}

/// 内容哈希：数据库 `sha256` 对 `scenarioId` + `objects` + `timeline` 的 jsonb 规范文本求值。
pub async fn content_hash(
    pool: &PgPool,
    package: &serde_json::Value,
) -> Result<String, AliothError> {
    let hash: String = sqlx::query_scalar(CONTENT_HASH_SQL)
        .bind(package["scenarioId"].clone())
        .bind(package["objects"].clone())
        .bind(package["timeline"].clone())
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(hash)
}

/// 评估行 `meta.c4d` 上的效果叶 id 与效果代价 id。
fn effect_references(effect_evaluations: &serde_json::Value) -> (Vec<i64>, Vec<i64>) {
    let mut effect_ids = Vec::new();
    let mut cost_ids = Vec::new();
    if let Some(items) = effect_evaluations.as_array() {
        for item in items {
            let c4d = item.get("meta").and_then(|meta| meta.get("c4d"));
            if let Some(ids) = c4d
                .and_then(|value| value.get("effectIds"))
                .and_then(|value| value.as_array())
            {
                effect_ids.extend(
                    ids.iter()
                        .filter_map(|value| value.as_str())
                        .filter_map(|raw| raw.parse::<i64>().ok()),
                );
            }
            if let Some(cost) = c4d
                .and_then(|value| value.get("effectCostId"))
                .and_then(|value| value.as_str())
                .and_then(|raw| raw.parse::<i64>().ok())
            {
                cost_ids.push(cost);
            }
        }
    }
    (effect_ids, cost_ids)
}

/// 时间线条目：14 类带业务时间的对象。
fn timeline_of(objects: &serde_json::Value) -> Vec<serde_json::Value> {
    let sources: [(&str, &str); 14] = [
        ("target", "targets"),
        ("scenario_event", "scenarioEvents"),
        ("mission", "missions"),
        ("exchange", "exchanges"),
        ("observation", "observations"),
        ("assessment", "assessments"),
        ("domain_event", "domainEvents"),
        ("intel_product", "intelProducts"),
        ("intel_requirement", "intelRequirements"),
        ("recon_task", "reconTasks"),
        ("recon_report", "reconReports"),
        ("receipt", "receipts"),
        ("loop_evaluation", "loopEvaluations"),
        ("damage_event", "damageEvents"),
    ];
    let mut timeline = Vec::new();
    for (kind, key) in sources {
        if let Some(items) = objects[key].as_array() {
            for item in items {
                timeline.push(serde_json::json!({
                    "kind": kind,
                    "id": item.get("id"),
                    "occurredAt": business_time(item),
                    "status": item
                        .get("timeline")
                        .or_else(|| item.get("meta"))
                        .and_then(|value| value.get("c4d"))
                        .and_then(|c4d| c4d.get("status")),
                }));
            }
        }
    }
    timeline
}

/// 导出：按 scenarioId 收集全链对象与时间线，落 `C4D-RPL` 行，返回回放 id 与回放包。
pub async fn export(
    pool: &PgPool,
    user_id: i64,
    scenario_id: i64,
) -> Result<serde_json::Value, AliothError> {
    let scenario: Option<serde_json::Value> = sqlx::query_scalar(SCENARIO_SQL)
        .bind(scenario_id)
        .fetch_optional(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    let Some(scenario) = scenario else {
        return Err(AliothError::NotFound(format!(
            "scenario {scenario_id} 不存在或不在 C4D 分区"
        )));
    };
    let sid = scenario_id.to_string();
    let mut missing_carriers = Vec::new();

    let targets = agg(pool, TARGETS_SQL, &sid).await?;
    let events = agg(pool, EVENTS_SQL, &sid).await?;
    let missions = agg(pool, MISSIONS_SQL, &sid).await?;
    let exchanges = agg(pool, EXCHANGES_SQL, &sid).await?;
    let observations = agg(pool, OBSERVATIONS_SQL, &sid).await?;
    let assessments = agg(pool, ASSESSMENTS_SQL, &sid).await?;
    let domain_events = agg(pool, DOMAIN_EVENTS_SQL, &sid).await?;
    // I 段与 R 段、回执、回环评估、毁伤事件：回放必须能重放整条回环，而不只是 K 段。
    let intel_products = agg(pool, INTEL_PRODUCTS_SQL, &sid).await?;
    let intel_requirements = agg(pool, INTEL_REQUIREMENTS_SQL, &sid).await?;
    let intel_sources = agg(pool, INTEL_SOURCES_SQL, &sid).await?;
    let recon_tasks = agg(pool, RECON_TASKS_SQL, &sid).await?;
    let recon_reports = agg(pool, RECON_REPORTS_SQL, &sid).await?;
    let receipts = agg(pool, RECEIPTS_SQL, &sid).await?;
    let loop_evaluations = agg(pool, LOOP_EVALUATIONS_SQL, &sid).await?;
    let damage_events = agg(pool, DAMAGE_EVENTS_SQL, &sid).await?;
    let effect_evaluations = agg_if_carrier(
        pool,
        "zc_id_oper-effect_evaluate",
        EFFECT_EVALUATIONS_SQL,
        &sid,
        &mut missing_carriers,
    )
    .await?;
    // 效果叶与效果代价：id 只在 effectEvaluate.meta.c4d 上，按 id 反查。
    let (effect_ids, cost_ids) = effect_references(&effect_evaluations);
    let mut effect_leaves = serde_json::Map::new();
    for (key, table, sql) in EFFECT_LEAVES.iter() {
        let leaves =
            agg_ids_if_carrier(pool, table, sql, &effect_ids, &mut missing_carriers).await?;
        effect_leaves.insert((*key).to_string(), leaves);
    }
    let effect_costs = agg_ids_if_carrier(
        pool,
        EFFECT_COST_TABLE,
        EFFECT_COSTS_SQL,
        &cost_ids,
        &mut missing_carriers,
    )
    .await?;
    // 快照只取本想定的（载荷行带 scenarioId），不混入其他想定的快照。
    let snapshots = agg(pool, SNAPSHOTS_SQL, &sid).await?;
    let snapshot_payloads = agg(pool, SNAPSHOT_PAYLOADS_SQL, &sid).await?;

    let objects = serde_json::json!({
        "targets": targets,
        "scenarioEvents": events,
        "missions": missions,
        "exchanges": exchanges,
        "observations": observations,
        "assessments": assessments,
        "domainEvents": domain_events,
        "intelProducts": intel_products,
        "intelRequirements": intel_requirements,
        "intelSources": intel_sources,
        "reconTasks": recon_tasks,
        "reconReports": recon_reports,
        "receipts": receipts,
        "loopEvaluations": loop_evaluations,
        "damageEvents": damage_events,
        "effectEvaluations": effect_evaluations,
        "effectLeaves": effect_leaves,
        "effectCosts": effect_costs,
        "snapshots": snapshots,
        "snapshotPayloads": snapshot_payloads,
    });
    // 时间线用业务发生时间（occurredAt / observedAt），没有业务时间的对象才退回行创建时间。
    let timeline = timeline_of(&objects);

    let mut package = serde_json::json!({
        "formatVersion": 1,
        "simulation": {"kind": "joint-training-simulation", "scenarioId": sid},
        "scenarioId": sid.to_string(),
        "scenario": scenario,
        "objects": objects,
        "timeline": timeline,
        "missingCarriers": missing_carriers,
        "hashAlgorithm": HASH_ALGORITHM,
        "exportedAt": chrono::Utc::now().to_rfc3339(),
    });
    let hash = content_hash(pool, &package).await?;
    package["contentHash"] = serde_json::Value::String(hash);

    let replay_id = append_even_log(
        pool,
        CODE_REPLAY,
        Some("scenario-replay"),
        None,
        serde_json::json!({ "scenarioId": sid.to_string(), "package": package }),
        user_id,
    )
    .await?;
    Ok(serde_json::json!({
        "replayId": replay_id.to_string(),
        "scenarioId": sid.to_string(),
        "contentHash": package["contentHash"],
        "package": package,
    }))
}
