//! exchange-ingest 领域层 — 转化执行（管线端点，写径）
//!
//! 关联约定（借用列，design §2.2）：IngestRecord（`ext_cta_extract.file_load`）以 `ak_source`
//! 数组含 job id 表达归属；TransformRule `active=true` 为生效规则集。
//! 规则脚本：`expression` 为**平台 Rhai 脚本**（唯一引擎；契约 = 按源行求值返回
//! `#{ "values": …, "drop_if_empty": [...] }`，见 `crate::rule_script`；源缺/算子失败 ⇒ 该列
//! 计 skipped）。MUST NOT 自建文法解析器或第二套求值器。
//!
//! 执行顺序契约（change `fix-cta-architecture-deepening` design D4/D5）：
//! 实际目标收敛（job / active rules / 归属 records）→ 严格模式授权
//! （job read+update、rule read、record read+update）→ `advance_operation_status`（唯一 guard）
//! → [`run_ingest_job_inner`] 的**单一事务**（record 回写 + 摘要 meta 同事务，晚失败整体回滚）。
//! 运营状态（`OP-RUNNING`/终态）恒在业务事务之外，best-effort，MUST NOT 作为提交凭证。

use common::permissions::require_resource_access_with_mode;
use common::AliothError;
use serde::Serialize;
use sqlx::PgPool;

use crate::file_load::{
    file_load_marker_matches, load_verified_file, resolve_import_roots, validate_import_path,
    FileLoadPlan, LoadedRows,
};
use crate::repositories::{
    ingest_discovery_run_meta, ingest_endpoint_settings, ingest_insert_file_record,
    ingest_job_exists, ingest_job_failed_records, ingest_job_meta, ingest_job_record_rows,
    ingest_lock_job, ingest_restore_failed_record, ingest_rule_rows_for_job,
    ingest_soft_delete_record, ingest_unbound_rule_rows, ingest_update_job_meta,
    ingest_update_record_timeline,
};
use common::status::{OPERATION_FAILED, OPERATION_RUNNING, OPERATION_SUCCEEDED};
use serde_json::Value;

/// 扩展声明面的实体键（业务名 ∪ 物理表名；`extensions/*.yaml` 两种口径都解析）。
const EXT_ENTITY_KEYS: &[&str] = &["ingest_job", "zc_id_oper-action_prj"];
/// 扩展声明面所属应用（`{base}/Apps/{app}/extensions/*.yaml`）。
const EXT_APP_CODE: &str = "cta-foundry";

/// NGAC 注册资源类型（复数形；= 单数 `ENTITY_NAME` + `s`，即 `crud` 通用写径派生名）。
/// `ingest_recordss` 双 s 形禁用。
pub(crate) const RESOURCE_INGEST_JOBS: &str = "ingest_jobs";
pub(crate) const RESOURCE_TRANSFORM_RULES: &str = "transform_rules";
pub(crate) const RESOURCE_INGEST_RECORDS: &str = "ingest_records";

/// 运行摘要 DTO（同时落 IngestJob `meta`）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestRunSummaryDto {
    #[serde(with = "common::serde_zuid")]
    pub job_id: i64,
    pub rules_applied: usize,
    pub records_total: usize,
    pub records_transformed: usize,
    pub fields_mapped: usize,
    pub skipped: usize,
    /// `drop-if-empty` 命中而软删的记录数（脏行不进清单、不被下游消费）。
    pub records_dropped: usize,
    /// 仅失败重跑：本次恢复并重新处理的失败记录数（全量执行不发布该键）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records_restored: Option<usize>,
}

/// 失败明细 DTO（`GET /ingest-jobs/{id}/failures`）：判脏行的原因与历次尝试。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestFailureDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    /// 失败时间（软删时刻，RFC3339）。
    pub failed_at: Option<String>,
    pub reason: Option<String>,
    /// `drop-if-empty` 命中（合并后仍为空）的字段。
    pub fields: Vec<String>,
    #[serde(with = "common::serde_zuid::opt")]
    pub rule_id: Option<i64>,
    /// 历次失败重跑留痕（每次恢复把上次失败追加进来）。
    pub attempts: Vec<Value>,
}

/// 逐记录转化的计数（全量执行与失败重跑共用）。
#[derive(Debug, Default, Clone, Copy)]
struct TransformCounts {
    records_transformed: usize,
    fields_mapped: usize,
    skipped: usize,
    records_dropped: usize,
}

/// 逐记录转化：多规则程序按序链式应用（后一程序作用于前一程序输出）；任一程序判脏 ⇒
/// 记失败原因并软删（不回写映射值）；记录级计数（非程序级）；有映射才回写。
async fn transform_records(
    tx: &mut sqlx::PgConnection,
    records: &[(i64, Option<Value>)],
    rule_ids: &[i64],
    mappings: &[String],
    user_id: i64,
) -> Result<TransformCounts, AliothError> {
    let mut counts = TransformCounts::default();
    let empty = Value::Object(serde_json::Map::new());
    for (record_id, timeline) in records {
        // NULL timeline 按空对象处理（无源字段 ⇒ 全部映射 skipped，不回写）
        let tl = timeline.as_ref().unwrap_or(&empty);
        let mut current = tl.clone();
        let mut mapped = 0;
        let mut skipped_rec = 0;
        let mut failure: Option<(i64, Vec<String>)> = None;
        for (index, program) in mappings.iter().enumerate() {
            let outcome = apply_rules(&current, program)?;
            mapped += outcome.mapped;
            skipped_rec += outcome.skipped;
            if outcome.dropped {
                failure = Some((rule_ids[index], outcome.drop_columns));
                break;
            }
            current = outcome.timeline;
        }
        if let Some((rule_id, columns)) = failure {
            // 脏行（drop-if-empty 命中）：软删并留失败原因，确保不进入记录清单/下游消费。
            let fields = Value::Array(columns.into_iter().map(Value::String).collect());
            ingest_soft_delete_record(&mut *tx, *record_id, user_id, &fields, rule_id).await?;
            counts.records_dropped += 1;
            counts.skipped += skipped_rec + 1;
            continue;
        }
        counts.fields_mapped += mapped;
        counts.skipped += skipped_rec;
        if mapped > 0 {
            ingest_update_record_timeline(&mut *tx, *record_id, &current, user_id).await?;
            counts.records_transformed += 1;
        }
    }
    Ok(counts)
}

/// 运行摘要写回 job `meta`：与既有 meta **合并**（不覆写）——file job 的 sourceKind/pipeline/
/// adapter 与装载标记 MUST 保留，否则二次 run / 血缘展示失真。
async fn persist_run_summary(
    tx: &mut sqlx::PgConnection,
    job_id: i64,
    user_id: i64,
    summary: &IngestRunSummaryDto,
    file_load_marker: Option<Value>,
) -> Result<(), AliothError> {
    let mut summary_json = serde_json::to_value(summary)
        .map_err(|e| AliothError::Internal(format!("exchange_ingest.run_ingest_job: {e}")))?;
    // `recordsRestored` 只在重跑响应里发布；落 meta 的运行摘要保持既有七键形状。
    if let Some(obj) = summary_json.as_object_mut() {
        obj.remove("recordsRestored");
    }
    let meta = match ingest_job_meta(&mut *tx, job_id).await? {
        Some(Value::Object(mut obj)) => {
            if let Value::Object(summary_obj) = &summary_json {
                for (key, value) in summary_obj {
                    obj.insert(key.clone(), value.clone());
                }
            }
            if let Some(marker) = file_load_marker {
                obj.insert("fileLoad".to_string(), marker);
            }
            Value::Object(obj)
        }
        _ => summary_json,
    };
    ingest_update_job_meta(&mut *tx, job_id, &meta, user_id).await
}

/// 转化执行的实际目标（preflight 收敛结果；`_inner` 直接复用，禁止二次读取）。
#[derive(Debug, Clone)]
pub struct IngestRunTarget {
    /// 生效规则 id（preflight `read` 集）
    pub rule_ids: Vec<i64>,
    /// 归属记录（id, timeline 原值；preflight `read`+`update` 集 = 写集上限）
    pub records: Vec<(i64, Option<serde_json::Value>)>,
    /// 规则脚本（每条 TransformRule expression = 一个经引擎校验的 Rhai 脚本）
    pub mappings: Vec<String>,
    /// file job 的装载计划（`meta.sourceKind = "file"`；非 file job = None）
    pub file_load: Option<FileLoadPlan>,
}

// ── transform 规则运行面（平台唯一引擎 = Rhai）─────────────────────────────
// 规则文本 = Rhai 脚本（契约见 `crate::rule_script` 头注）；本模块与写径共用同一校验/求值入口，
// MUST NOT 自建文法解析器或解释器（`openspec/specs/expression-engine/spec.md`）。
pub use crate::rule_script::{apply_rules, RuleOutcome};

/// 实际目标收敛（preflight 首步）：job 存在 → 生效规则非空 → 归属记录集。
///
/// 非法配置（job 缺失 / 无生效规则）在此返回 4xx，早于状态与业务副作用。
pub async fn resolve_ingest_run_target(
    pool: &PgPool,
    job_id: i64,
) -> Result<IngestRunTarget, AliothError> {
    crate::ext_schema::ensure_ext_cta_extract_schema(pool).await?;
    if !ingest_job_exists(pool, job_id).await? {
        return Err(AliothError::NotFound(format!(
            "ingest_jobs {job_id} not found"
        )));
    }
    // 规则作用域：优先本作业绑定的规则（assemble 写入 context.jobId）；
    // 作业无绑定规则时回退**唯一**通用规则（历史/手工规则的后向兼容）。
    // 多条通用规则并存 ⇒ fail-closed：静默全量应用正是跨作业串味的成因，
    // 须由使用者显式绑定（或在 UI 停用多余规则）后重跑。
    let mut rules = ingest_rule_rows_for_job(pool, job_id).await?;
    if rules.is_empty() {
        rules = ingest_unbound_rule_rows(pool).await?;
        if rules.len() > 1 {
            return Err(AliothError::BadRequest(format!(
                "exchange_ingest.run_ingest_job: 作业 {job_id} 无绑定规则，且存在 {} 条通用规则——                 通用规则多条并存会跨作业串味；请为作业绑定规则（重新组装）或停用多余规则",
                rules.len()
            )));
        }
    }
    if rules.is_empty() {
        return Err(AliothError::BadRequest(
            "exchange_ingest.run_ingest_job: 无生效转化规则（本作业无绑定规则，且无通用 active 规则）"
                .to_string(),
        ));
    }
    let mappings: Vec<String> = rules
        .iter()
        .filter_map(|(id, _, expr)| {
            expr.as_deref().map(|e| {
                crate::rule_script::validate_functions(e)
                    .map_err(|err| {
                        crate::rule_script::validation_error(format!("规则 {id}：{err}"))
                    })
                    .map(|()| e.to_string())
            })
        })
        .collect::<Result<Vec<_>, AliothError>>()?;
    let records = ingest_job_record_rows(pool, job_id).await?;
    let meta = ingest_job_meta(pool, job_id).await?;
    let file_load = match meta.as_ref() {
        Some(meta) => resolve_file_load_plan(pool, job_id, meta).await?,
        None => None,
    };
    Ok(IngestRunTarget {
        rule_ids: rules.iter().map(|(id, _, _)| *id).collect(),
        records,
        mappings,
        file_load,
    })
}

/// file job 装载计划收敛（job meta → 锚点 run → endpoint roots → 白名单校验）。
///
/// 非 file job ⇒ None；file job 元数据缺失/不合法 ⇒ 4xx fail-closed（不静默跳过装载）。
/// `already_loaded` = meta 标记 sha256 命中 **或** 同 runRef 记录已存在（幂等跳过）。
async fn resolve_file_load_plan(
    pool: &PgPool,
    job_id: i64,
    meta: &serde_json::Value,
) -> Result<Option<FileLoadPlan>, AliothError> {
    if meta.get("sourceKind").and_then(|v| v.as_str()) != Some("file") {
        return Ok(None);
    }
    let pipeline = meta.get("pipeline");
    let run_ref = pipeline
        .and_then(|p| p.get("runRef"))
        .and_then(|v| v.as_i64())
        .ok_or_else(|| {
            AliothError::BadRequest(format!("file job {job_id} 缺 meta.pipeline.runRef"))
        })?;
    let endpoint_id = pipeline
        .and_then(|p| p.get("endpointId"))
        .and_then(|v| v.as_i64())
        .ok_or_else(|| {
            AliothError::BadRequest(format!("file job {job_id} 缺 meta.pipeline.endpointId"))
        })?;
    let adapter: crate::llm_adapter::FileAdapterDto =
        serde_json::from_value(meta.get("adapter").cloned().ok_or_else(|| {
            AliothError::BadRequest(format!(
                "file job {job_id} 缺 meta.adapter（组装未存 adapter）"
            ))
        })?)
        .map_err(|e| {
            AliothError::BadRequest(format!("file job {job_id} meta.adapter 非法：{e}"))
        })?;

    let anchor = ingest_discovery_run_meta(pool, run_ref)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("锚点 run {run_ref} 不存在")))?;
    if anchor.get("scope").and_then(|v| v.as_str()) != Some("file") {
        return Err(AliothError::BadRequest(format!(
            "run {run_ref} 非 file 发现锚点"
        )));
    }
    let rel_path = anchor
        .get("filePath")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AliothError::BadRequest(format!("锚点 run {run_ref} 缺 meta.filePath")))?;
    let sha256 = anchor
        .get("sha256")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AliothError::BadRequest(format!("锚点 run {run_ref} 缺 meta.sha256")))?
        .to_string();

    let settings = ingest_endpoint_settings(pool, endpoint_id)
        .await?
        .ok_or_else(|| {
            AliothError::NotFound(format!("connection_endpoints {endpoint_id} not found"))
        })?;
    let settings_roots: Vec<String> = settings
        .get("roots")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let allowed = resolve_import_roots(&settings_roots);
    let path = validate_import_path(&allowed, rel_path)?;

    // 幂等键 = runRef + sha256 双命中（同 runRef 但指纹变化 ⇒ 新装载）。
    let already_loaded = file_load_marker_matches(meta, run_ref, &sha256);

    Ok(Some(FileLoadPlan {
        run_ref,
        sha256,
        path,
        adapter,
        already_loaded,
    }))
}

/// 严格模式授权（preflight 次步）：job read+update、实际生效规则 read、目标 records read+update。
///
/// 授权集合 = 本次写集上限（事务内不再引入新目标）。`standalone = true` 保持 no-PDP。
pub async fn authorize_ingest_effects(
    pool: &PgPool,
    user_id: i64,
    job_id: i64,
    target: &IngestRunTarget,
    standalone: bool,
) -> Result<(), AliothError> {
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_INGEST_JOBS,
        job_id,
        "read",
        standalone,
    )
    .await?;
    for rule_id in &target.rule_ids {
        require_resource_access_with_mode(
            pool,
            user_id,
            RESOURCE_TRANSFORM_RULES,
            *rule_id,
            "read",
            standalone,
        )
        .await?;
    }
    for (record_id, _) in &target.records {
        require_resource_access_with_mode(
            pool,
            user_id,
            RESOURCE_INGEST_RECORDS,
            *record_id,
            "read",
            standalone,
        )
        .await?;
        require_resource_access_with_mode(
            pool,
            user_id,
            RESOURCE_INGEST_RECORDS,
            *record_id,
            "update",
            standalone,
        )
        .await?;
    }
    // file 装载步会创建新的 ingest_records 行 ⇒ 写授权按 `create` 前置（资源键 0 = 新建哨兵，
    // 沿 exchange-archive restore 的既有口径）；已装载（幂等跳过）时不引入新写目标。
    if target
        .file_load
        .as_ref()
        .is_some_and(|plan| !plan.already_loaded)
    {
        require_resource_access_with_mode(
            pool,
            user_id,
            RESOURCE_INGEST_RECORDS,
            0,
            "create",
            standalone,
        )
        .await?;
    }
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_INGEST_JOBS,
        job_id,
        "update",
        standalone,
    )
    .await
}

/// 动作反馈错误文本上限（design D2：错误只发布有界、脱敏文本）。
pub const FEEDBACK_MAX_CHARS: usize = 240;

/// 单个空白分隔 token 的 URL 脱敏（`scheme://user:pass@host/path?token=…` → `scheme://***@host/path`）。
fn redact_url_token(token: &str) -> String {
    let Some(scheme_end) = token.find("://") else {
        return token.to_string();
    };
    let (scheme, rest) = token.split_at(scheme_end + 3);
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let tail = &rest[authority_end..];
    let tail = tail.split(['?', '#']).next().unwrap_or("");
    let host = match authority.rsplit_once('@') {
        Some((_, host)) => format!("***@{host}"),
        None => authority.to_string(),
    };
    format!("{scheme}{host}{tail}")
}

/// 动作反馈的有界脱敏文本：URL 凭据去除 + 截断到 [`FEEDBACK_MAX_CHARS`] 字符。
///
/// 这是本服务**唯一**的错误文本出口变换；调用点 MUST NOT 直接把 `e.to_string()` 落反馈。
pub fn sanitize_feedback_text(raw: &str) -> String {
    let redacted = raw
        .split_whitespace()
        .map(redact_url_token)
        .collect::<Vec<_>>()
        .join(" ");
    if redacted.chars().count() <= FEEDBACK_MAX_CHARS {
        return redacted;
    }
    let mut bounded: String = redacted.chars().take(FEEDBACK_MAX_CHARS).collect();
    bounded.push('…');
    bounded
}

/// 命令 handler 的错误出口变换（design D2 敏感边界）。
///
/// 原始数据库/约束/序列化错误文本（可能回显行值）MUST NOT 进入 HTTP 反馈，
/// 一律降级为不含原文的定长说明；其余变体经 [`sanitize_feedback_text`] 有界脱敏。
/// 掩蔽前 MUST 先落服务端日志（可诊断性：敏感边界只对外，不吞内部证据）。
pub fn bounded_command_error(err: AliothError) -> AliothError {
    match err {
        AliothError::Database(original) => {
            log::error!(
                "[exchange-ingest] 命令执行数据库错误（对外掩蔽，原始错误如下）：{original}"
            );
            AliothError::Database(
                "命令执行失败：数据库错误（原始错误按敏感边界不对外发布）".to_string(),
            )
        }
        AliothError::Serialization(original) => {
            log::error!(
                "[exchange-ingest] 命令执行序列化错误（对外掩蔽，原始错误如下）：{original}"
            );
            AliothError::Internal(
                "命令执行失败：序列化错误（原始错误按敏感边界不对外发布）".to_string(),
            )
        }
        AliothError::Internal(msg) => AliothError::Internal(sanitize_feedback_text(&msg)),
        AliothError::BadRequest(msg) if msg.starts_with("约束违反") => {
            log::error!("[exchange-ingest] 命令执行约束违反（对外掩蔽，原始错误如下）：{msg}");
            AliothError::BadRequest(
                "请求与数据库约束冲突（原始错误按敏感边界不对外发布）".to_string(),
            )
        }
        other => other,
    }
}

/// 转化执行入口。
///
/// 顺序：目标收敛 → 严格授权 → file 装载前置（白名单/指纹/解析，事务外只读）→
/// `advance_operation_status`（guard 只在其内部）→ 单一事务业务（装载行插入 + 映射 + 摘要）。
/// 状态写径为 best-effort（字典未就绪/写失败 ⇒ 告警，不影响转化结果，也不证明业务提交）。
pub async fn run_ingest_job(
    pool: &PgPool,
    user_id: i64,
    job_id: i64,
    standalone: bool,
) -> Result<IngestRunSummaryDto, AliothError> {
    let target = resolve_ingest_run_target(pool, job_id).await?;
    authorize_ingest_effects(pool, user_id, job_id, &target, standalone).await?;
    // file job 装载前置步：单次打开读取（哈希 + 解析同一 buffer，无 TOCTOU）+ 有界解析；
    // 事务外只读，失败不产生任何写。
    let loaded_rows = match &target.file_load {
        Some(plan) if !plan.already_loaded => {
            Some(load_verified_file(&plan.path, &plan.adapter, &plan.sha256)?)
        }
        _ => None,
    };
    // 入口门禁：声明的状态机校验当前 → OP-RUNNING（未声明该迁移 ⇒ 400），并顺手置状态。
    crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        job_id,
        EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        OPERATION_RUNNING,
        "start",
    )
    .await?;
    let outcome = run_ingest_job_inner(pool, user_id, job_id, target, loaded_rows).await;
    let terminal = if outcome.is_ok() {
        OPERATION_SUCCEEDED
    } else {
        OPERATION_FAILED
    };
    // 出口写径 best-effort（结果已定，状态写失败/未声明迁移只告警，不改变返回）。
    let _ = crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        job_id,
        EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        terminal,
        if outcome.is_ok() { "finish" } else { "fail" },
    )
    .await;
    outcome
}

/// 转化执行主体：record 回写与 job 摘要 meta 在**同一事务**（design D5）。
///
/// 任一 record 回写或摘要写入失败 ⇒ 整个 run 回滚（不留部分转化），返回错误由出口写
/// `OP-FAILED`（事务外 best-effort）。其余目标来自 preflight；file job 的装载行在同一
/// 事务内插入并追加进写集（`target.records`），故装载失败时零残留。
async fn run_ingest_job_inner(
    pool: &PgPool,
    user_id: i64,
    job_id: i64,
    mut target: IngestRunTarget,
    loaded_rows: Option<LoadedRows>,
) -> Result<IngestRunSummaryDto, AliothError> {
    crate::ext_schema::ensure_ext_cta_extract_schema(pool).await?;
    common::telemetry::trace_span!("exchange_ingest::run_ingest_job", {
        let mut tx = pool.begin().await.map_err(AliothError::from)?;
        // 同 job 并发 run 串行化（file 装载防重 + record 回写均在该锁后）。
        ingest_lock_job(&mut *tx, job_id).await?;
        let mut file_load_marker: Option<serde_json::Value> = None;
        if let Some(rows) = loaded_rows {
            let plan = target
                .file_load
                .clone()
                .ok_or_else(|| AliothError::Internal("file 装载行存在但装载计划缺失".into()))?;
            // 事务内复检（锁后）：runRef + sha256 双命中 ⇒ 并发/前次已装载，幂等跳过。
            let already_loaded = ingest_job_meta(&mut *tx, job_id)
                .await?
                .map(|meta| file_load_marker_matches(&meta, plan.run_ref, &plan.sha256))
                .unwrap_or(false);
            if !already_loaded {
                for (index, row) in rows.rows.iter().enumerate() {
                    let timeline = serde_json::Value::Object(row.clone());
                    let record_id = ingest_insert_file_record(
                        &mut tx,
                        job_id,
                        plan.run_ref,
                        index + 1,
                        &timeline,
                        user_id,
                    )
                    .await?;
                    let _ = common::ngac_grants::ensure_resource_oa_tx(
                        &mut tx,
                        &common::ngac_grants::ResourceOaSpec {
                            o_name: format!("{RESOURCE_INGEST_RECORDS}-{record_id}"),
                            resource_type: RESOURCE_INGEST_RECORDS,
                            resource_id: record_id,
                            resource_identifier: None,
                            // OA 表对 auth_users 有 FK；测试假用户 ⇒ NULL（与锚点同口径）
                            created_by: None,
                            policy_class_name: None,
                        },
                    )
                    .await;
                    target.records.push((record_id, Some(timeline)));
                }
                file_load_marker = Some(serde_json::json!({
                    "runRef": plan.run_ref,
                    "sha256": plan.sha256,
                    "rows": rows.rows.len(),
                }));
            }
        }
        let counts = transform_records(
            &mut tx,
            &target.records,
            &target.rule_ids,
            &target.mappings,
            user_id,
        )
        .await?;
        let summary = IngestRunSummaryDto {
            job_id,
            rules_applied: target.rule_ids.len(),
            records_total: target.records.len(),
            records_transformed: counts.records_transformed,
            fields_mapped: counts.fields_mapped,
            skipped: counts.skipped,
            records_dropped: counts.records_dropped,
            records_restored: None,
        };
        persist_run_summary(&mut tx, job_id, user_id, &summary, file_load_marker).await?;
        tx.commit().await.map_err(AliothError::from)?;
        Ok(summary)
    })
}

/// 失败范围重跑入口（change `add-ingest-failure-trail-and-rerun-failed`，design D2 / D3）。
///
/// 记录集 = 本任务带失败标记（`timeline._failure`）的软删行；为空 ⇒ 404 且零写入（不触发
/// 状态推进）。授权前置与状态机守卫同全量执行；不触碰文件装载计划（已装载行不重复装载）。
pub async fn rerun_failed_ingest_job(
    pool: &PgPool,
    user_id: i64,
    job_id: i64,
    standalone: bool,
) -> Result<IngestRunSummaryDto, AliothError> {
    let mut target = resolve_ingest_run_target(pool, job_id).await?;
    target.records = ingest_job_failed_records(pool, job_id).await?;
    target.file_load = None;
    if target.records.is_empty() {
        return Err(AliothError::NotFound(format!(
            "exchange_ingest.rerun_failed: 作业 {job_id} 没有可重跑的失败记录"
        )));
    }
    authorize_ingest_effects(pool, user_id, job_id, &target, standalone).await?;
    crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        job_id,
        EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        OPERATION_RUNNING,
        "start",
    )
    .await?;
    let outcome = rerun_failed_ingest_job_inner(pool, user_id, job_id, target).await;
    let terminal = if outcome.is_ok() {
        OPERATION_SUCCEEDED
    } else {
        OPERATION_FAILED
    };
    let _ = crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        job_id,
        EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        terminal,
        if outcome.is_ok() { "finish" } else { "fail" },
    )
    .await;
    outcome
}

/// 失败重跑主体：恢复（留痕）+ 重新转化 + 摘要 meta 在**同一事务**。
async fn rerun_failed_ingest_job_inner(
    pool: &PgPool,
    user_id: i64,
    job_id: i64,
    target: IngestRunTarget,
) -> Result<IngestRunSummaryDto, AliothError> {
    crate::ext_schema::ensure_ext_cta_extract_schema(pool).await?;
    common::telemetry::trace_span!("exchange_ingest::rerun_failed_ingest_job", {
        let mut tx = pool.begin().await.map_err(AliothError::from)?;
        ingest_lock_job(&mut *tx, job_id).await?;
        // 事务内复检（锁后）：并发重跑 / 期间已被恢复的行不再命中。
        let failed = ingest_job_failed_records(&mut *tx, job_id).await?;
        if failed.is_empty() {
            return Err(AliothError::NotFound(format!(
                "exchange_ingest.rerun_failed: 作业 {job_id} 没有可重跑的失败记录"
            )));
        }
        for (record_id, _) in &failed {
            ingest_restore_failed_record(&mut *tx, *record_id, user_id).await?;
        }
        // 以恢复后的行（已剥离 `_failure`）作为重新转化的输入。
        let restored_ids: Vec<i64> = failed.iter().map(|(id, _)| *id).collect();
        let records: Vec<(i64, Option<Value>)> = ingest_job_record_rows(&mut *tx, job_id)
            .await?
            .into_iter()
            .filter(|(id, _)| restored_ids.contains(id))
            .collect();
        let counts = transform_records(
            &mut tx,
            &records,
            &target.rule_ids,
            &target.mappings,
            user_id,
        )
        .await?;
        let summary = IngestRunSummaryDto {
            job_id,
            rules_applied: target.rule_ids.len(),
            records_total: failed.len(),
            records_transformed: counts.records_transformed,
            fields_mapped: counts.fields_mapped,
            skipped: counts.skipped,
            records_dropped: counts.records_dropped,
            records_restored: Some(failed.len()),
        };
        persist_run_summary(&mut tx, job_id, user_id, &summary, None).await?;
        tx.commit().await.map_err(AliothError::from)?;
        Ok(summary)
    })
}

/// 失败明细读径（`GET /ingest-jobs/{id}/failures`，design D4）：任务须存在且可读；
/// 每条记录做 `ingest_records` 读判定，不可见即不出现（与不存在同形）。
pub async fn list_ingest_failures(
    pool: &PgPool,
    user_id: i64,
    job_id: i64,
    standalone: bool,
) -> Result<Vec<IngestFailureDto>, AliothError> {
    crate::ext_schema::ensure_ext_cta_extract_schema(pool).await?;
    if !ingest_job_exists(pool, job_id).await? {
        return Err(AliothError::NotFound(format!(
            "ingest_jobs {job_id} not found"
        )));
    }
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_INGEST_JOBS,
        job_id,
        "read",
        standalone,
    )
    .await?;
    type FailureRow = (
        i64,
        Option<String>,
        Option<String>,
        Option<chrono::DateTime<chrono::Utc>>,
        Option<Value>,
        Option<Value>,
    );
    let rows: Vec<FailureRow> = sqlx::query_as(
        r#"SELECT id, code, notice, deleted_at, timeline->'_failure', timeline->'_attempts'
             FROM ext_cta_extract.file_load
            WHERE $1 = ANY(ak_source) AND deleted_at IS NOT NULL AND timeline ? '_failure'
            ORDER BY id"#,
    )
    .bind(job_id)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let mut out = Vec::new();
    for (id, code, name, failed_at, failure, attempts) in rows {
        if require_resource_access_with_mode(
            pool,
            user_id,
            RESOURCE_INGEST_RECORDS,
            id,
            "read",
            standalone,
        )
        .await
        .is_err()
        {
            continue;
        }
        let failure = failure.unwrap_or(Value::Null);
        let fields = failure
            .get("fields")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        out.push(IngestFailureDto {
            id,
            code,
            name,
            failed_at: failed_at.map(|at| at.to_rfc3339()),
            reason: failure
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_string),
            fields,
            rule_id: failure.get("ruleId").and_then(Value::as_i64),
            attempts: attempts
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default(),
        });
    }
    Ok(out)
}

/// 正式晋级入口（供复核晋级消费，Task 4）：解析静态坐标 `TX/FHC/↓_EP` 后物化 canonical 事实。
///
/// 原始源行/候选行 MUST NOT 经本函数改写（各自类别保留）；本函数只**另写**正式事实行。
/// 坐标解析失败 ⇒ fail-closed（禁以假坐标落行）；坐标读取与事实写入分属两事务，
/// 事实写入自身（事件/标量/桥）在同一事务内。
pub async fn promote_canonical_fact(
    pool: &PgPool,
    input: crate::canonical_fact::CanonicalFactInput,
    user_id: i64,
) -> Result<i64, AliothError> {
    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    let coords = ontology_binding::resolve_conn(&mut tx, ("TX", "FHC", "↓_EP"))
        .await
        .map_err(AliothError::from)?;
    tx.commit().await.map_err(AliothError::from)?;
    if coords.0.is_none() || coords.1.is_none() || coords.2.is_none() {
        // 坐标解析不全 ⇒ 早失败；MUST NOT 落到「写不可见行」的路径。
        return Err(AliothError::BadRequest(
            "canonical 事实缺少完整本体坐标（TX/FHC/↓_EP 解析失败）：拒绝晋级".into(),
        ));
    }
    crate::canonical_fact::materialize_exchange_fact(pool, input, coords, user_id).await
}

// ── file 导入组装（add-foundry-auto-file-import D5）──────────────────────────

/// 组装请求：锚点 run（exchange-source 已落指纹）+ 已确认 adapter。
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssembleRequestDto {
    #[serde(rename = "runId")]
    #[serde(with = "common::serde_zuid")]
    pub run_id: i64,
    #[serde(rename = "endpointId")]
    #[serde(with = "common::serde_zuid")]
    pub endpoint_id: i64,
    pub adapter: crate::llm_adapter::FileAdapterDto,
}

/// adapter → Rhai 规则脚本（列映射 + 行级清洗指令）；生成后 MUST 过引擎校验。
pub fn adapter_to_script(
    adapter: &crate::llm_adapter::FileAdapterDto,
) -> Result<String, AliothError> {
    crate::rule_script::adapter_to_script(adapter)
}

/// 组装：锚点 run 校验 → 规则落 form-mapping → job 落 oper-action（meta.pipeline）。
/// 返回 job id。执行复用既有 `POST /ingest-jobs/{id}/run`。
pub async fn assemble_file_import_job(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    req: &AssembleRequestDto,
) -> Result<i64, AliothError> {
    // 锚点 run 存在性 + 读授权（跨服务资源按 string 类型名判定）
    require_resource_access_with_mode(
        pool,
        user_id,
        "discovery_runs",
        req.run_id,
        "read",
        standalone,
    )
    .await?;
    // fail-closed：锚点 run MUST 存在且为 file 发现锚点（防任意 id 直通）
    let anchor_meta: serde_json::Value = sqlx::query_scalar(
        r#"SELECT meta FROM isahl."zc_id_oper-observe_prj" WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(req.run_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AliothError::NotFound(format!("锚点 run {} 不存在", req.run_id)))?;
    if anchor_meta.get("scope").and_then(|s| s.as_str()) != Some("file") {
        return Err(AliothError::BadRequest(format!(
            "run {} 非 file 发现锚点",
            req.run_id
        )));
    }
    // 组装期校验自证：脚本 MUST 过平台引擎（语法 + 白名单），不留给运行期
    let expression = adapter_to_script(&req.adapter)?;
    crate::rule_script::validate_functions(&expression)?;

    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    let rule_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_form-mapping"
               (code, notice, expression, active, context, valid_at, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, TRUE, $4, NOW(), $5, $5)
           RETURNING id"#,
    )
    .bind(format!("FILEADP-R{}", req.run_id))
    .bind(format!("文件导入规则 锚点 {}", req.run_id))
    .bind(&expression)
    .bind(serde_json::json!({
        "engine": "rhai",
        "kind": "transform-rules",
        "runId": req.run_id,
        "endpointId": req.endpoint_id,
        "confidence": req.adapter.confidence,
    }))
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    let _ = common::ngac_grants::ensure_resource_oa_tx(
        &mut tx,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("{RESOURCE_TRANSFORM_RULES}-{rule_id}"),
            resource_type: RESOURCE_TRANSFORM_RULES,
            resource_id: rule_id,
            resource_identifier: None,
            created_by: None,
            policy_class_name: None,
        },
    )
    .await?;

    // 叶表坐标契约（§6.12）：oper-action_prj 是 lifecycle 叶表，写径 MUST 带 dk_* 三坐标；
    // 坐标取 ingest-pipeline 块声明（JB/FHC/↓_GG），值经 ontology_binding 解析，禁硬编码 ZUID。
    const FILE_IMPORT_JOB_COORD: (&str, &str, &str) = ("JB", "FHC", "↓_GG");
    let (Some(dk_scene), Some(dk_factor), Some(dk_function)) =
        ontology_binding::resolve_conn(&mut tx, FILE_IMPORT_JOB_COORD)
            .await
            .map_err(AliothError::from_sqlx)?
    else {
        return Err(AliothError::ServiceUnavailable(
            "文件导入作业坐标未解析（JB/FHC/↓_GG）⇒ fail-closed，不写无坐标作业行".into(),
        ));
    };

    let job_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_oper-action_prj"
               (code, notice, meta,
                dk_scene, dk_factor, dk_function,
                created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $7)
           RETURNING id"#,
    )
    .bind(format!("FILEADP-J{}", req.run_id))
    .bind(format!("文件导入作业 锚点 {}", req.run_id))
    .bind(serde_json::json!({
        "pipeline": {
            "steps": ["detect", "anchor", "generate", "review", "assemble", "run"],
            "runRef": req.run_id,
            "endpointId": req.endpoint_id,
        },
        "sourceKind": "file",
        // run 装载前置步的唯一 adapter 来源（adapterSchema 版本门面另存锚点 run）
        "adapter": &req.adapter,
    }))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    let _ = common::ngac_grants::ensure_resource_oa_tx(
        &mut tx,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("{RESOURCE_INGEST_JOBS}-{job_id}"),
            resource_type: RESOURCE_INGEST_JOBS,
            resource_id: job_id,
            resource_identifier: None,
            created_by: None,
            policy_class_name: None,
        },
    )
    .await?;

    // 规则↔作业绑定：规则 context 记 jobId，运行期只取本作业规则（防跨作业串味）。
    sqlx::query(
        r#"UPDATE isahl."zc_id_form-mapping"
              SET context = COALESCE(context, '{}'::jsonb) || jsonb_build_object('jobId', $2::text)
            WHERE id = $1"#,
    )
    .bind(rule_id)
    .bind(job_id.to_string())
    .execute(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;

    tx.commit().await.map_err(AliothError::from)?;
    Ok(job_id)
}

// ── 片段抽取 / 候选复核（Task 4）────────────────────────────────────────────
//
// 语义（design D3 抽取/候选复核 + delta「Candidate review and formal fact promotion」）：
// - ExtractionRun = `zc_id_oper-action_prj`（`XR-` 码；与 IngestJob 同表不同语义，
//   通用清单由 IngestJob::ROW_FILTER 排除）；片段/候选 = `zc_id_even-log`（`FR-`/`CF-` 码，
//   dk_* 留空 ⇒ 永不满足 canonical 谓词；object timeline `kind` 判别）；
// - 执行顺序契约（同 run_ingest_job）：目标收敛 → 严格授权实际读写集 → 幂等复检 →
//   `advance_operation_status`（guard 只在其内部）→ 解析（事务外，逐页/行失败隔离）→
//   单一事务（片段 + 候选 + 运行 meta）→ 出口状态 best-effort；
// - 同文件/同 run 重放幂等：meta `extraction.fileSha256` 与下载 buffer 指纹双命中 ⇒
//   不再插入片段/候选（并发路径在行锁后二次复检）；
// - 晋级必经 Task 1 `materialize_exchange_fact`（code = `CAND-CF{id}` 幂等键）；
//   低置信（<0.8）候选晋级必须显式 `acknowledgeLowConfidence`。

use std::sync::Arc;

use common::ngac_org::accessible_resource_ids;
use framework_file_manager::{resolve_local_root, FileManager, FileService, SqlxFileRepository};
use rust_decimal::Decimal;
use sqlx::Row;

use crate::extraction::{
    self, CandidateDraft, FragmentDraft, SourceKind, SourceLocator, DOCX_PARSER,
    LOW_CONFIDENCE_THRESHOLD, PDF_FULLTEXT_PAGE_RASTER_PARSER, PDF_PARSER_FULLTEXT, RULE_PROPOSER,
    TABLE_PARSER, TEXT_PARSER,
};
use crate::models::{
    CandidateFactDto, ContentFragmentDto, ExtractionRunDto, PromoteCandidateRequest,
    PromoteCandidateResult,
};
use crate::repositories::{
    candidate_fact_row, candidate_rows_for_run, ensure_extraction_user_ua, extraction_lock_run,
    extraction_run_meta, extraction_run_row, extraction_update_run_meta, insert_candidate_fact,
    insert_content_fragment, insert_extraction_run, mark_candidate_promoted,
    source_artifact_receipt, succeeded_run_for_artifact,
};

/// NGAC 注册资源类型（复数形；gateway-host 组合根注册 + seed 覆盖）。
pub(crate) const RESOURCE_EXTRACTION_RUNS: &str = "extraction_runs";
pub(crate) const RESOURCE_CONTENT_FRAGMENTS: &str = "content_fragments";
pub(crate) const RESOURCE_CANDIDATE_FACTS: &str = "candidate_facts";

/// 抽取运行状态机实体键（`cta-foundry/extensions/statemachines.yaml` 声明面）。
/// 物理载体已迁 ext_cta_extract（change migrate-extraction-store-to-ext-adapter）；
/// 实体键保持（状态机按实体名声明），表名提示同步。
const EXTRACTION_EXT_ENTITY_KEYS: &[&str] = &["extraction_run", "ext_cta_extract.extraction_run"];

/// 平台 file-manager 服务（本地后端；根解析与 exchange-source/门户同源 `resolve_local_root`）。
fn platform_file_service(pool: &PgPool) -> FileService {
    let root = resolve_local_root(None);
    let manager = Arc::new(FileManager::local_only(root, ""));
    let storage = manager.default_backend();
    FileService::new(
        storage,
        Box::new(SqlxFileRepository::new(pool.clone())),
        pool.clone(),
        manager,
    )
}

fn file_error(e: framework_file_manager::FileError) -> AliothError {
    match e {
        framework_file_manager::FileError::NotFound(id) => {
            AliothError::NotFound(format!("文件 {id} 不存在"))
        }
        framework_file_manager::FileError::InvalidKey(msg)
        | framework_file_manager::FileError::Config(msg) => AliothError::BadRequest(msg),
        other => AliothError::Internal(other.to_string()),
    }
}

/// 运行执行回执（wire；片段/候选按 id 升序装配自库行，重放同形）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionRunSummaryDto {
    #[serde(with = "common::serde_zuid")]
    pub run_id: i64,
    /// `succeeded` | `partial` | `failed`（partial = 有片段且有错误，不以成功摘要掩盖）。
    pub status: String,
    pub source_kind: String,
    /// 同文件（sha256 双命中）重放 ⇒ true，且不产生重复片段/候选。
    pub replayed: bool,
    pub fragments: Vec<ContentFragmentDto>,
    pub candidates: Vec<CandidateFactDto>,
    /// 逐页/行/文档失败项（失败隔离；空 = 无失败）。
    pub errors: Vec<serde_json::Value>,
    /// 运行摘要（parser/OCR/提议器版本 + 计数 + LLM 未配置显式标记）。
    pub summary: serde_json::Value,
}

/// 创建抽取运行（对一张原件回执）。
///
/// 授权：回执（`source_artifacts` read 可见集）+ 文件（`files` read）+ 集合 create；
/// 回执不存在/不可见一律 404（不泄露存在性）。
pub async fn create_extraction_run(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    artifact_id: i64,
    name: Option<String>,
) -> Result<ExtractionRunDto, AliothError> {
    crate::ext_schema::ensure_ext_cta_extract_schema(pool).await?;
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(pool).await?;
    let (_, file_id) = source_artifact_receipt(pool, artifact_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("原件回执 {artifact_id} 不存在")))?;
    // 读取集授权（可见性语义：不可见 = NotFound，不泄露回执/文件存在性）。
    ensure_ext_visible(
        pool,
        user_id,
        "source_artifacts",
        ExtRowTable::ArtifactReceipt,
        artifact_id,
    )
    .await?;
    ensure_visible(pool, user_id, "files", file_id).await?;
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_EXTRACTION_RUNS,
        0,
        "create",
        standalone,
    )
    .await?;

    let display = name.unwrap_or_else(|| format!("抽取运行 原件 {artifact_id}"));
    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    let (id, code) =
        insert_extraction_run(&mut *tx, &display, artifact_id, file_id, user_id).await?;
    let _ = common::ngac_grants::ensure_resource_oa_tx(
        &mut tx,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("{RESOURCE_EXTRACTION_RUNS}-{id}"),
            resource_type: RESOURCE_EXTRACTION_RUNS,
            resource_id: id,
            resource_identifier: None,
            created_by: None,
            policy_class_name: None,
        },
    )
    .await;
    ensure_extraction_user_ua(&mut tx, user_id).await?;
    tx.commit().await.map_err(AliothError::from)?;
    Ok(ExtractionRunDto {
        id,
        code,
        name: Some(display),
        artifact_id,
        file_id,
        status: "created".into(),
        created_at: None,
    })
}

/// 可见性判定（不可见 = NotFound：不泄露资源存在性；与 investigation-case 观察同口径）。
async fn ensure_visible(
    pool: &PgPool,
    user_id: i64,
    resource_type: &str,
    resource_id: i64,
) -> Result<(), AliothError> {
    let visible = accessible_resource_ids(pool, user_id, resource_type, "read")
        .await
        .map_err(AliothError::from_sqlx)?;
    if visible.contains(&resource_id) {
        Ok(())
    } else {
        Err(AliothError::NotFound(format!(
            "{resource_type} {resource_id} 不存在"
        )))
    }
}

/// ext 载体行门表（静态字面；跨 crate 读 ext_cta_source 属受权共享读）。
#[derive(Clone, Copy)]
enum ExtRowTable {
    Run,
    Candidate,
    ArtifactReceipt,
}

/// 行门谓词（创建者 ∪ 行 OA 关联子查询；$1=id、$2=user、$3=资源类型；表名静态字面）。
static RUN_ROW_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "SELECT EXISTS(SELECT 1 FROM ext_cta_extract.extraction_run r WHERE {PREDICATE})",
        PREDICATE = ROW_PREDICATE
    )
});
static CANDIDATE_ROW_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "SELECT EXISTS(SELECT 1 FROM ext_cta_extract.candidate_fact r WHERE {PREDICATE})",
        PREDICATE = ROW_PREDICATE
    )
});
static ARTIFACT_ROW_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "SELECT EXISTS(SELECT 1 FROM ext_cta_source.source_artifact r WHERE {PREDICATE})",
        PREDICATE = ROW_PREDICATE
    )
});
const ROW_PREDICATE: &str = r#"r.id = $1 AND r.deleted_at IS NULL
                  AND (r.created_by_id = $2
                       OR EXISTS(
                           SELECT 1 FROM isahl_auth.ngac_association a
                             JOIN isahl_auth.ngac_object_attribute oa
                               ON oa.id = a.fk_object_attribute
                            WHERE oa.resource_type = $3 AND oa.fk_resource = $1
                              AND oa.deleted_at IS NULL AND a.deleted_at IS NULL
                              AND a.fk_user_attribute = ANY(
                                  SELECT ua_id FROM isahl_auth.effective_ua_ids($2))))"#;

async fn ext_row_accessible(
    pool: &PgPool,
    user_id: i64,
    resource_type: &str,
    table: ExtRowTable,
    id: i64,
) -> Result<bool, AliothError> {
    let sql: &'static str = match table {
        ExtRowTable::Run => RUN_ROW_SQL.as_str(),
        ExtRowTable::Candidate => CANDIDATE_ROW_SQL.as_str(),
        ExtRowTable::ArtifactReceipt => ARTIFACT_ROW_SQL.as_str(),
    };
    sqlx::query_scalar::<_, bool>(sql)
        .bind(id)
        .bind(user_id)
        .bind(resource_type)
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)
}

/// ext 行写门：集合门（PDP id=0：策略/admin/集合关联）+ 行门（同上）。
/// 未过行门 ⇒ NotFound（不泄露存在性，与既有 ensure_visible 口径一致）。
async fn require_ext_row_update(
    pool: &PgPool,
    user_id: i64,
    resource_type: &str,
    table: ExtRowTable,
    id: i64,
    standalone: bool,
) -> Result<(), AliothError> {
    require_resource_access_with_mode(pool, user_id, resource_type, 0, "update", standalone)
        .await?;
    if ext_row_accessible(pool, user_id, resource_type, table, id).await? {
        Ok(())
    } else {
        Err(AliothError::NotFound(format!(
            "{resource_type} {id} 不存在"
        )))
    }
}

/// ext 行可见（读）：OA 三态可见集 ∪ 创建者/关联（ext 行不参与 lifecycle 推导 ⇒ 补创建者）。
async fn ensure_ext_visible(
    pool: &PgPool,
    user_id: i64,
    resource_type: &str,
    table: ExtRowTable,
    id: i64,
) -> Result<(), AliothError> {
    let visible = accessible_resource_ids(pool, user_id, resource_type, "read")
        .await
        .map_err(AliothError::from_sqlx)?;
    if visible.contains(&id) || ext_row_accessible(pool, user_id, resource_type, table, id).await? {
        return Ok(());
    }
    Err(AliothError::NotFound(format!(
        "{resource_type} {id} 不存在"
    )))
}

/// 执行抽取运行。
///
/// 幂等：meta `extraction.fileSha256` 与本次下载 buffer 指纹双命中 ⇒ 直接装配库内
/// 片段/候选返回（`replayed=true`），不插入重复行；并发首跑在行锁后二次复检。
/// 部分失败：页/行错误隔离记录，`partial`（有片段有错误）/ `failed`（零片段）显式可见。
pub async fn execute_extraction_run(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    run_id: i64,
) -> Result<ExtractionRunSummaryDto, AliothError> {
    crate::ext_schema::ensure_ext_cta_extract_schema(pool).await?;
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(pool).await?;
    // 1) 目标收敛：run 行 + 回执 + 文件。
    let run_row = extraction_run_row(pool, run_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("extraction_runs {run_id} not found")))?;
    let meta: serde_json::Value = run_row.try_get("meta").map_err(AliothError::from_sqlx)?;
    let pipeline = meta
        .get("pipeline")
        .cloned()
        .ok_or_else(|| AliothError::Internal("抽取运行缺 meta.pipeline".into()))?;
    let artifact_id = pipeline
        .get("artifactId")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(|| AliothError::Internal("抽取运行缺 meta.pipeline.artifactId".into()))?;
    let file_id = pipeline
        .get("fileId")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(|| AliothError::Internal("抽取运行缺 meta.pipeline.fileId".into()))?;

    // 2) 授权实际读写集（严格模式，早于状态与副作用）。
    require_ext_row_update(
        pool,
        user_id,
        RESOURCE_EXTRACTION_RUNS,
        ExtRowTable::Run,
        run_id,
        standalone,
    )
    .await?;
    ensure_ext_visible(
        pool,
        user_id,
        "source_artifacts",
        ExtRowTable::ArtifactReceipt,
        artifact_id,
    )
    .await?;
    ensure_visible(pool, user_id, "files", file_id).await?;

    // 3) 事务外只读：下载字节（同一 buffer 算指纹，无 TOCTOU）。
    let download = platform_file_service(pool)
        .download(file_id)
        .await
        .map_err(file_error)?;
    let sha256 = {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(&download.data);
        hex::encode(hasher.finalize())
    };

    // 4) 幂等复检（下载后）：同文件指纹命中 ⇒ 重放（装配库内行，零插入）。
    let prior = extraction_run_meta(pool, run_id)
        .await?
        .and_then(|meta| meta.get("extraction").cloned());
    if extraction_marker_matches(prior.as_ref(), file_id, &sha256) {
        let fragments = fragment_dtos_for_run(pool, run_id).await?;
        let candidates = candidate_dtos_for_run(pool, run_id).await?;
        let extraction = prior.expect("命中标记必存在");
        return Ok(assemble_summary(
            run_id,
            extraction.clone(),
            fragments,
            candidates,
            true,
        ));
    }

    // 5) 新建面授权（片段/候选 create 哨兵 0 — 与 file 装载行同口径）。
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_CONTENT_FRAGMENTS,
        0,
        "create",
        standalone,
    )
    .await?;
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_CANDIDATE_FACTS,
        0,
        "create",
        standalone,
    )
    .await?;

    // 6) 入口状态门禁 → OP-RUNNING（未声明迁移 ⇒ 400）。
    crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        run_id,
        EXTRACTION_EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        OPERATION_RUNNING,
        "start",
    )
    .await?;

    // 7) 解析（事务外；逐页/行失败隔离）+ 候选提议（共享 LLM 优先，未配置回退规则）。
    let outcome = extract_and_propose(
        pool,
        &download.data,
        &download.content_type,
        &download.filename,
    )
    .await;

    // 8) 单一事务：行锁 → 幂等复检 → 插片段 → 插候选 → meta 写回 → 提交。
    let run_outcome = persist_extraction(pool, user_id, run_id, file_id, &sha256, outcome).await;
    let persisted = run_outcome?;

    // 9) 出口状态 best-effort：succeeded ⇒ OP-SUCCEEDED，否则 OP-FAILED（失败可见）。
    let terminal = if persisted.status == "succeeded" {
        OPERATION_SUCCEEDED
    } else {
        OPERATION_FAILED
    };
    let _ = crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        run_id,
        EXTRACTION_EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        terminal,
        if persisted.status == "succeeded" {
            "finish"
        } else {
            "fail"
        },
    )
    .await;

    Ok(assemble_summary(
        run_id,
        persisted.extraction,
        persisted.fragments,
        persisted.candidates,
        false,
    ))
}

/// 幂等标记命中：`extraction.fileId` + `extraction.fileSha256` 双相等。
fn extraction_marker_matches(
    extraction: Option<&serde_json::Value>,
    file_id: i64,
    sha256: &str,
) -> bool {
    extraction
        .map(|marker| {
            marker.get("fileId").and_then(|v| v.as_str()) == Some(&file_id.to_string())
                && marker.get("fileSha256").and_then(|v| v.as_str()) == Some(sha256)
        })
        .unwrap_or(false)
}

/// 解析 + 候选提议（事务外；返回入库载荷）。
struct ExtractionOutcome {
    source_kind: SourceKind,
    fragments: Vec<FragmentDraft>,
    candidates: Vec<CandidateDraft>,
    errors: Vec<extraction::ExtractionErrorItem>,
    /// 片段级解析器/OCR 版本记录（meta 血缘）。
    parser: &'static str,
    ocr_engine: Option<String>,
    /// 候选提议器（`rule/v1` 或 `llm/<model>`）。
    proposer: String,
    /// LLM 未配置（真实降级显式标记；规则提议仍在，不伪造）。
    llm_unconfigured: bool,
}

async fn extract_and_propose(
    pool: &PgPool,
    data: &[u8],
    content_type: &str,
    filename: &str,
) -> ExtractionOutcome {
    let mut errors = Vec::new();
    let Some(source_kind) = SourceKind::resolve(content_type, filename) else {
        return ExtractionOutcome {
            source_kind: SourceKind::Text,
            fragments: Vec::new(),
            candidates: Vec::new(),
            errors: vec![extraction::ExtractionErrorItem {
                scope: "document".into(),
                page: None,
                line: None,
                reason: format!(
                    "不支持的媒体类型（content-type={content_type}，文件={filename}）；\
                     白名单：CSV/XLSX/XLS/ODS/JSONL + DOCX + PDF + 扫描图片 + 纯文本"
                ),
            }],
            parser: "none",
            ocr_engine: None,
            proposer: String::new(),
            llm_unconfigured: false,
        };
    };
    let mut outcome = match source_kind {
        SourceKind::Text => {
            let (fragments, errs) = extraction::extract_text_fragments(data).unwrap_or_else(|e| {
                (
                    Vec::new(),
                    vec![extraction::ExtractionErrorItem::document(e.to_string())],
                )
            });
            ExtractionOutcome {
                source_kind,
                parser: TEXT_PARSER,
                fragments,
                errors: errs,
                candidates: Vec::new(),
                ocr_engine: None,
                proposer: String::new(),
                llm_unconfigured: false,
            }
        }
        SourceKind::Pdf => {
            match extraction::extract_pdf_fragments(data) {
                Ok(outcome) => {
                    let mut fragments = outcome.fragments;
                    let mut errs = outcome.errors;
                    let scanned_pages = outcome.scanned_pages;
                    let mut ocr_engine = None;
                    let mut parser = PDF_PARSER_FULLTEXT;
                    if !scanned_pages.is_empty() {
                        // 混合扫描 PDF：空文本页逐页栅格化 → OCR（整本渲染一次，仅取所需页）。
                        parser = PDF_FULLTEXT_PAGE_RASTER_PARSER;
                        match extraction::render_pdf_pages(data, 150) {
                            Ok(pages) => {
                                let by_page: std::collections::BTreeMap<u32, &[u8]> = pages
                                    .iter()
                                    .map(|(page, png)| (*page, png.as_slice()))
                                    .collect();
                                for page in &scanned_pages {
                                    match by_page.get(page) {
                                    Some(png) => {
                                        let (ocr, ocr_errors) =
                                            extraction::extract_ocr_fragments(pool, png, "image/png")
                                                .await;
                                        let (mapped, mapped_errors) =
                                            extraction::pdf_page_fragments(*page, ocr, ocr_errors);
                                        fragments.extend(mapped);
                                        errs.extend(mapped_errors);
                                        if ocr_engine.is_none() {
                                            ocr_engine = extraction::ocr_route_summary(pool).await;
                                        }
                                    }
                                    None => errs.push(extraction::ExtractionErrorItem {
                                        scope: "page".into(),
                                        page: Some(*page),
                                        line: None,
                                        reason:
                                            "该页无文本层（扫描页）且栅格化结果缺少该页：内容未抽取"
                                                .to_string(),
                                    }),
                                }
                                }
                            }
                            Err(render_error) => {
                                for page in &scanned_pages {
                                    errs.push(extraction::ExtractionErrorItem {
                                    scope: "page".into(),
                                    page: Some(*page),
                                    line: None,
                                    reason: format!(
                                        "该页无文本层（扫描页）且栅格化不可用：{render_error}；该页内容未抽取"
                                    ),
                                });
                                }
                            }
                        }
                        // 页序稳定（解析页 + OCR 页混排后按页码重排；稳定排序保持页内序）。
                        fragments.sort_by_key(extraction::fragment_page);
                    }
                    ExtractionOutcome {
                        source_kind,
                        parser,
                        fragments,
                        errors: errs,
                        candidates: Vec::new(),
                        ocr_engine,
                        proposer: String::new(),
                        llm_unconfigured: false,
                    }
                }
                Err(e) => {
                    let mut fragments = Vec::new();
                    let mut errs = vec![extraction::ExtractionErrorItem::document(e.to_string())];
                    let mut ocr_engine = None;
                    match extraction::render_pdf_pages(data, 150) {
                        Ok(pages) => {
                            for (page, png) in pages {
                                let (ocr, ocr_errors) =
                                    extraction::extract_ocr_fragments(pool, &png, "image/png")
                                        .await;
                                let (mapped, mapped_errors) =
                                    extraction::pdf_page_fragments(page, ocr, ocr_errors);
                                fragments.extend(mapped);
                                errs.extend(mapped_errors);
                                if ocr_engine.is_none() {
                                    ocr_engine = extraction::ocr_route_summary(pool).await;
                                }
                            }
                        }
                        Err(render_error) => {
                            errs.push(extraction::ExtractionErrorItem::document(format!(
                                "无文本层 PDF 栅格化失败：{render_error}"
                            )));
                        }
                    }
                    ExtractionOutcome {
                        source_kind,
                        parser: "pdf-raster+ocr-sidecar",
                        fragments,
                        errors: errs,
                        candidates: Vec::new(),
                        ocr_engine,
                        proposer: String::new(),
                        llm_unconfigured: false,
                    }
                }
            }
        }
        SourceKind::Ocr => {
            let (fragments, errs) =
                extraction::extract_ocr_fragments(pool, data, content_type).await;
            // OCR 引擎版本：选路结果（sidecar 探测成功才有；失败 = 显式错误项）。
            let ocr_engine = extraction::ocr_route_summary(pool).await;
            ExtractionOutcome {
                source_kind,
                parser: "ocr-sidecar",
                fragments,
                errors: errs,
                candidates: Vec::new(),
                ocr_engine,
                proposer: String::new(),
                llm_unconfigured: false,
            }
        }
        SourceKind::Docx => match extraction::extract_docx_parts(data) {
            Ok(parts) => {
                let mut fragments = parts.text_fragments;
                let mut errs = parts.errors;
                let mut ocr_engine = None;
                for image in parts.media {
                    let (ocr_fragments, ocr_errors) =
                        extraction::extract_ocr_fragments(pool, &image.bytes, &image.mime).await;
                    if ocr_engine.is_none() {
                        ocr_engine = extraction::ocr_route_summary(pool).await;
                    }
                    fragments.extend(extraction::docx_image_fragments(image.index, ocr_fragments));
                    errs.extend(ocr_errors.into_iter().map(|mut item| {
                        item.reason = format!("DOCX 内嵌图片 #{}：{}", image.index, item.reason);
                        item
                    }));
                }
                ExtractionOutcome {
                    source_kind,
                    parser: DOCX_PARSER,
                    fragments,
                    errors: errs,
                    candidates: Vec::new(),
                    ocr_engine,
                    proposer: String::new(),
                    llm_unconfigured: false,
                }
            }
            Err(e) => ExtractionOutcome {
                source_kind,
                parser: DOCX_PARSER,
                fragments: Vec::new(),
                errors: vec![extraction::ExtractionErrorItem::document(e.to_string())],
                candidates: Vec::new(),
                ocr_engine: None,
                proposer: String::new(),
                llm_unconfigured: false,
            },
        },
        SourceKind::Table => {
            let (fragments, errs) = extraction::extract_table_fragments(data, filename);
            ExtractionOutcome {
                source_kind,
                parser: TABLE_PARSER,
                fragments,
                errors: errs,
                candidates: Vec::new(),
                ocr_engine: None,
                proposer: String::new(),
                llm_unconfigured: false,
            }
        }
    };
    errors.append(&mut outcome.errors);

    // 候选提议：表格行走映射模板审批面（既有转化管线），不重复提议；
    // 文本/PDF/OCR 片段先试共享 LLM，未配置回退规则提议并显式标记降级。
    let text_fragments: Vec<FragmentDraft> = outcome
        .fragments
        .iter()
        .filter(|f| !matches!(f.locator, SourceLocator::Table { .. }))
        .cloned()
        .collect();
    if text_fragments.is_empty() {
        outcome.errors = errors;
        return outcome;
    }
    match extraction::propose_candidates_llm(pool, &text_fragments).await {
        Ok(Some(proposal)) => {
            outcome.candidates = proposal.drafts;
            outcome.proposer = proposal.proposer;
            outcome.llm_unconfigured = false;
        }
        Ok(None) => {
            outcome.candidates = extraction::propose_candidates_rule(&text_fragments);
            outcome.proposer = RULE_PROPOSER.to_string();
            outcome.llm_unconfigured = true;
        }
        Err(e) => {
            // LLM 调用/解析失败：规则提议仍在（降级可见），document 级错误项记录原因。
            outcome.candidates = extraction::propose_candidates_rule(&text_fragments);
            outcome.proposer = RULE_PROPOSER.to_string();
            outcome.llm_unconfigured = true;
            errors.push(extraction::ExtractionErrorItem::document(format!(
                "LLM 候选提议失败（已回退规则提议）：{e}"
            )));
        }
    }
    outcome.errors = errors;
    outcome
}

/// 入库载荷（单事务持久化的产物 + 运行 meta 血缘）。
struct PersistedExtraction {
    status: String,
    fragments: Vec<ContentFragmentDto>,
    candidates: Vec<CandidateFactDto>,
    extraction: serde_json::Value,
}

async fn persist_extraction(
    pool: &PgPool,
    user_id: i64,
    run_id: i64,
    file_id: i64,
    sha256: &str,
    outcome: ExtractionOutcome,
) -> Result<PersistedExtraction, AliothError> {
    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    // 行锁 + 锁后幂等复检（并发 execute 串行化；同文件指纹命中 ⇒ 放弃本次插入）。
    extraction_lock_run(&mut *tx, run_id).await?;
    let meta = extraction_run_meta(&mut *tx, run_id)
        .await?
        .unwrap_or_default();
    if extraction_marker_matches(meta.get("extraction"), file_id, sha256) {
        // 并发首跑已提交：以库内行为准（本结果弃用）。
        let fragments = fragment_dtos_for_run(&mut *tx, run_id).await?;
        let candidates = candidate_dtos_for_run(&mut *tx, run_id).await?;
        let extraction = meta.get("extraction").cloned().unwrap_or_default();
        tx.commit().await.map_err(AliothError::from)?;
        return Ok(PersistedExtraction {
            status: extraction
                .get("status")
                .and_then(|s| s.as_str())
                .unwrap_or("succeeded")
                .to_string(),
            fragments,
            candidates,
            extraction,
        });
    }

    let now = chrono::Utc::now().to_rfc3339();
    let mut fragment_ids: Vec<i64> = Vec::with_capacity(outcome.fragments.len());
    for draft in &outcome.fragments {
        let notice = fragment_notice(&draft.locator);
        let locator_json = serde_json::to_value(&draft.locator)
            .map_err(|e| AliothError::Internal(format!("locator 序列化失败：{e}")))?;
        let timeline = serde_json::json!({
            "kind": "extraction-fragment",
            "runId": run_id.to_string(),
            "locator": locator_json,
            "truncated": draft.truncated,
            "extractor": draft.extractor,
            "extractedAt": now,
        });
        let id = insert_content_fragment(
            &mut *tx,
            run_id,
            file_id,
            &notice,
            &draft.text,
            &timeline,
            user_id,
        )
        .await?;
        let _ = common::ngac_grants::ensure_resource_oa_tx(
            &mut tx,
            &common::ngac_grants::ResourceOaSpec {
                o_name: format!("{RESOURCE_CONTENT_FRAGMENTS}-{id}"),
                resource_type: RESOURCE_CONTENT_FRAGMENTS,
                resource_id: id,
                resource_identifier: None,
                created_by: None,
                policy_class_name: None,
            },
        )
        .await;
        fragment_ids.push(id);
    }

    let mut candidate_ids: Vec<i64> = Vec::with_capacity(outcome.candidates.len());
    for draft in &outcome.candidates {
        let fragment_refs: Vec<String> = draft
            .fragment_indexes
            .iter()
            .filter_map(|index| fragment_ids.get(*index).map(|id| id.to_string()))
            .collect();
        let kind = draft
            .proposed
            .get("kind")
            .and_then(|k| k.as_str())
            .unwrap_or("candidate");
        let review_required = draft.confidence < LOW_CONFIDENCE_THRESHOLD;
        let summary = draft.proposed.to_string();
        let notice = format!("候选：{kind}");
        let timeline = serde_json::json!({
            "kind": "candidate-fact",
            "runId": run_id.to_string(),
            "fragmentIds": fragment_refs.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "proposed": draft.proposed,
            "confidence": draft.confidence,
            "attribution": draft.attribution.as_str(),
            "reviewRequired": review_required,
            "reviewStatus": "pending",
            "proposer": draft.proposer,
            "proposedAt": now,
        });
        let id = insert_candidate_fact(
            &mut *tx, run_id, file_id, &notice, &summary, &timeline, user_id,
        )
        .await?;
        let _ = common::ngac_grants::ensure_resource_oa_tx(
            &mut tx,
            &common::ngac_grants::ResourceOaSpec {
                o_name: format!("{RESOURCE_CANDIDATE_FACTS}-{id}"),
                resource_type: RESOURCE_CANDIDATE_FACTS,
                resource_id: id,
                resource_identifier: None,
                created_by: None,
                policy_class_name: None,
            },
        )
        .await;
        candidate_ids.push(id);
    }

    // 运行 meta：抽取标记 + 血缘（parser/OCR/提议器/提示词版本 + 计数 + 失败项）。
    let status = if outcome.errors.is_empty() {
        "succeeded"
    } else if !outcome.fragments.is_empty() {
        "partial"
    } else {
        "failed"
    };
    let error_values: Vec<serde_json::Value> = outcome
        .errors
        .iter()
        .map(|e| serde_json::to_value(e).expect("错误项序列化"))
        .collect();
    let extraction_marker = serde_json::json!({
        "fileId": file_id.to_string(),
        "fileSha256": sha256,
        "sourceKind": outcome.source_kind.as_str(),
        "status": status,
        "fragmentCount": fragment_ids.len(),
        "fragmentIds": fragment_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "candidateCount": candidate_ids.len(),
        "errorCount": outcome.errors.len(),
        "errors": error_values,
        "versions": {
            "parser": outcome.parser,
            "ocrEngine": outcome.ocr_engine,
            "proposer": outcome.proposer,
            "promptVersion": extraction::CANDIDATE_PROMPT_VERSION,
        },
        "llmUnconfigured": outcome.llm_unconfigured,
        "executedAt": now,
        "executedBy": user_id.to_string(),
    });
    let mut merged = meta;
    if !merged.is_object() {
        merged = serde_json::json!({});
    }
    if let Some(object) = merged.as_object_mut() {
        object.insert("extraction".into(), extraction_marker.clone());
    }
    extraction_update_run_meta(&mut *tx, run_id, &merged, user_id).await?;
    tx.commit().await.map_err(AliothError::from)?;

    // DTO 装配复用行读取（单源形状）。
    let fragments = fragment_dtos_for_run(pool, run_id).await?;
    let candidates = candidate_dtos_for_run(pool, run_id).await?;
    Ok(PersistedExtraction {
        status: status.to_string(),
        fragments,
        candidates,
        extraction: extraction_marker,
    })
}

/// 片段人读标题（按变体）。
fn fragment_notice(locator: &SourceLocator) -> String {
    match locator {
        SourceLocator::Table { sheet, row, .. } => format!("表格 {sheet} 行 {row}"),
        SourceLocator::Pdf { page, .. } => format!("PDF 第 {page} 页"),
        SourceLocator::Ocr { page, .. } => format!("OCR 第 {page} 页"),
        SourceLocator::Text { line, .. } => format!("文本 行 {line}"),
        SourceLocator::Docx {
            paragraph,
            image_index,
            ..
        } => match (image_index, paragraph) {
            (Some(index), _) => format!("DOCX 图片 #{index}"),
            (None, Some(paragraph)) => format!("DOCX 段落 {paragraph}"),
            _ => "DOCX 片段".to_string(),
        },
    }
}

/// 从库行装配片段 DTO（单源形状；timeline `kind=extraction-fragment`）。
async fn fragment_dtos_for_run<'c, E>(
    db: E,
    run_id: i64,
) -> Result<Vec<ContentFragmentDto>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    let rows = crate::repositories::fragment_rows_for_run(db, run_id).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let id: i64 = row.try_get("id").map_err(AliothError::from_sqlx)?;
        let comments: Option<String> = row.try_get("comments").map_err(AliothError::from_sqlx)?;
        let timeline: serde_json::Value =
            row.try_get("timeline").map_err(AliothError::from_sqlx)?;
        let run_ref = timeline
            .get("runId")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or_default();
        out.push(ContentFragmentDto {
            id,
            run_id: run_ref,
            locator: timeline.get("locator").cloned().unwrap_or_default(),
            text: comments.unwrap_or_default(),
            truncated: timeline
                .get("truncated")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            extractor: timeline.get("extractor").cloned().unwrap_or_default(),
            columns: timeline
                .get("locator")
                .and_then(|l| l.get("columns"))
                .and_then(|c| c.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        });
    }
    Ok(out)
}

/// 从库行装配候选 DTO（单源形状；timeline `kind=candidate-fact`）。
async fn candidate_dtos_for_run<'c, E>(
    db: E,
    run_id: i64,
) -> Result<Vec<CandidateFactDto>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    let rows = candidate_rows_for_run(db, run_id).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(candidate_dto_from_row(row)?);
    }
    Ok(out)
}

/// 候选行 → DTO。
fn candidate_dto_from_row(row: &sqlx::postgres::PgRow) -> Result<CandidateFactDto, AliothError> {
    let id: i64 = row.try_get("id").map_err(AliothError::from_sqlx)?;
    let timeline: serde_json::Value = row.try_get("timeline").map_err(AliothError::from_sqlx)?;
    let run_ref = timeline
        .get("runId")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or_default();
    Ok(CandidateFactDto {
        id,
        run_id: run_ref,
        fragment_ids: timeline
            .get("fragmentIds")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        proposed: timeline.get("proposed").cloned().unwrap_or_default(),
        confidence: timeline
            .get("confidence")
            .and_then(|v| v.as_f64())
            .unwrap_or_default(),
        review_required: timeline
            .get("reviewRequired")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        review_status: timeline
            .get("reviewStatus")
            .and_then(|v| v.as_str())
            .unwrap_or("pending")
            .to_string(),
        proposer: timeline
            .get("proposer")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        attribution: timeline
            .get("attribution")
            .and_then(|v| v.as_str())
            .unwrap_or("matched")
            .to_string(),
        fact_id: timeline
            .get("factId")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<i64>().ok()),
    })
}

/// 执行回执装配（meta 血缘 + 库行 DTO + 计数摘要）。
fn assemble_summary(
    run_id: i64,
    extraction: serde_json::Value,
    fragments: Vec<ContentFragmentDto>,
    candidates: Vec<CandidateFactDto>,
    replayed: bool,
) -> ExtractionRunSummaryDto {
    let summary = serde_json::json!({
        "fragmentCount": fragments.len(),
        "candidateCount": candidates.len(),
        "errorCount": extraction.get("errorCount").and_then(|v| v.as_u64()).unwrap_or(0),
        "parser": extraction.get("versions").and_then(|v| v.get("parser")).cloned().unwrap_or_default(),
        "ocrEngine": extraction.get("versions").and_then(|v| v.get("ocrEngine")).cloned().unwrap_or_default(),
        "proposer": extraction.get("versions").and_then(|v| v.get("proposer")).cloned().unwrap_or_default(),
        "llmUnconfigured": extraction.get("llmUnconfigured").and_then(|v| v.as_bool()).unwrap_or(false),
    });
    ExtractionRunSummaryDto {
        run_id,
        status: extraction
            .get("status")
            .and_then(|s| s.as_str())
            .unwrap_or("succeeded")
            .to_string(),
        source_kind: extraction
            .get("sourceKind")
            .and_then(|s| s.as_str())
            .unwrap_or("text")
            .to_string(),
        replayed,
        fragments,
        candidates,
        errors: extraction
            .get("errors")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default(),
        summary,
    }
}

/// 运行候选清单（授权：run 可见 + 候选按 `candidate_facts` read 可见集求交）。
pub async fn list_candidates_for_run(
    pool: &PgPool,
    user_id: i64,
    run_id: i64,
) -> Result<Vec<CandidateFactDto>, AliothError> {
    extraction_run_row(pool, run_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("extraction_runs {run_id} not found")))?;
    ensure_ext_visible(
        pool,
        user_id,
        RESOURCE_EXTRACTION_RUNS,
        ExtRowTable::Run,
        run_id,
    )
    .await?;
    let candidates = candidate_dtos_for_run(pool, run_id).await?;
    let visible = accessible_resource_ids(pool, user_id, RESOURCE_CANDIDATE_FACTS, "read")
        .await
        .map_err(AliothError::from_sqlx)?;
    // ext 行可见 = OA 可见集 ∪ 创建者/关联（行门同口径；逐行兜底）。
    let mut out = Vec::new();
    for candidate in candidates {
        if visible.contains(&candidate.id)
            || ext_row_accessible(
                pool,
                user_id,
                RESOURCE_CANDIDATE_FACTS,
                ExtRowTable::Candidate,
                candidate.id,
            )
            .await?
        {
            out.push(candidate);
        }
    }
    Ok(out)
}

/// 文档 adapter 生成：只读 run/片段 + 共享 LLM；无文件读、无写库。
pub async fn generate_document_adapter_for_run(
    pool: &PgPool,
    user_id: i64,
    run_id: i64,
    target_fields: &[String],
    doc_type_hint: Option<&str>,
) -> Result<crate::document_adapter::DocumentAdapterDto, AliothError> {
    extraction_run_row(pool, run_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("extraction_runs {run_id} not found")))?;
    ensure_ext_visible(
        pool,
        user_id,
        RESOURCE_EXTRACTION_RUNS,
        ExtRowTable::Run,
        run_id,
    )
    .await?;
    let fragments = fragment_dtos_for_run(pool, run_id).await?;
    if fragments.is_empty() {
        return Err(AliothError::BadRequest(
            "抽取运行无片段：无法生成文档 adapter".to_string(),
        ));
    }
    let sample = document_sample_text(&fragments);
    let allow_table_columns = fragments.iter().any(|fragment| {
        fragment
            .locator
            .get("type")
            .and_then(|value| value.as_str())
            == Some("table")
    });
    let service = load_document_llm(pool).await?;
    crate::document_adapter::generate_document_adapter(
        &service,
        &sample,
        target_fields,
        doc_type_hint,
        allow_table_columns,
    )
    .await
    .map_err(map_adapter_gen_error)
}

/// 文档 adapter 应用：确定性执行 → 候选（pending）；同 adapterHash 重放幂等。
pub async fn apply_document_adapter_to_run(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    run_id: i64,
    adapter: &crate::document_adapter::DocumentAdapterDto,
    acknowledge_low_confidence: bool,
) -> Result<crate::document_adapter::DocumentAdapterApplyResultDto, AliothError> {
    let row = extraction_run_row(pool, run_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("extraction_runs {run_id} not found")))?;
    ensure_ext_visible(
        pool,
        user_id,
        RESOURCE_EXTRACTION_RUNS,
        ExtRowTable::Run,
        run_id,
    )
    .await?;
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_CANDIDATE_FACTS,
        0,
        "create",
        standalone,
    )
    .await?;
    require_ext_row_update(
        pool,
        user_id,
        RESOURCE_EXTRACTION_RUNS,
        ExtRowTable::Run,
        run_id,
        standalone,
    )
    .await?;
    crate::document_adapter::validate_document_adapter(adapter).map_err(map_adapter_gen_error)?;
    if adapter.confidence < LOW_CONFIDENCE_THRESHOLD && !acknowledge_low_confidence {
        return Err(AliothError::BadRequest(format!(
            "文档 adapter 置信度 {} 低于阈值 {LOW_CONFIDENCE_THRESHOLD}：需 acknowledgeLowConfidence=true",
            adapter.confidence
        )));
    }
    let hash = document_adapter_hash(adapter)?;
    let file_id = run_meta_file_id(&row)?;

    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    extraction_lock_run(&mut *tx, run_id).await?;
    let meta = extraction_run_meta(&mut *tx, run_id)
        .await?
        .unwrap_or_else(|| serde_json::json!({}));
    // 只对**当前抽取版本**的片段生效：重跑抽取会追加新 FR- 行，旧 FR- 不软删。
    let current_fragment_ids: Option<Vec<String>> = meta
        .pointer("/extraction/fragmentIds")
        .and_then(|value| value.as_array())
        .map(|ids| {
            ids.iter()
                .filter_map(|id| id.as_str().map(String::from))
                .collect()
        });
    let mut version_warnings = Vec::new();
    let fragments: Vec<crate::models::ContentFragmentDto> = match &current_fragment_ids {
        Some(ids) => fragment_dtos_for_run(&mut *tx, run_id)
            .await?
            .into_iter()
            .filter(|fragment| ids.contains(&fragment.id.to_string()))
            .collect(),
        None => {
            version_warnings.push("运行未记录片段版本（旧 run）：按全部片段执行".to_string());
            fragment_dtos_for_run(&mut *tx, run_id).await?
        }
    };
    if fragments.is_empty() {
        return Err(AliothError::BadRequest(
            "抽取运行无当前版本片段：请先执行抽取".to_string(),
        ));
    }
    let drafts: Vec<FragmentDraft> = fragments
        .iter()
        .map(|fragment| {
            let locator: SourceLocator = serde_json::from_value(fragment.locator.clone())
                .map_err(|e| AliothError::Internal(format!("片段定位器反序列化失败：{e}")))?;
            Ok(FragmentDraft {
                locator,
                text: fragment.text.clone(),
                truncated: fragment.truncated,
                extractor: "stored",
                columns: fragment.columns.clone(),
            })
        })
        .collect::<Result<Vec<_>, AliothError>>()?;
    let has_table_fragments = drafts
        .iter()
        .any(|fragment| matches!(fragment.locator, SourceLocator::Table { .. }));
    if !has_table_fragments
        && adapter.fields.iter().any(|field| {
            matches!(
                field.locator,
                crate::document_adapter::DocumentLocatorDto::TableColumn { .. }
            )
        })
    {
        return Err(AliothError::BadRequest(
            "该运行无表格片段：table_column locator 不适用（请用 label 或 line_regex）".to_string(),
        ));
    }
    let (applied, mut warnings) = crate::document_adapter::apply_document_adapter(&drafts, adapter);
    warnings.extend(version_warnings);
    if applied.is_empty() {
        return Err(AliothError::BadRequest(
            "adapter 未命中任何字段（检查 label/column/pattern 是否与片段文本一致）".to_string(),
        ));
    }
    let applied_fragment_ids: Vec<String> = fragments
        .iter()
        .map(|fragment| fragment.id.to_string())
        .collect();
    let mut applied_sorted = applied_fragment_ids.clone();
    applied_sorted.sort();
    let prior_candidate_ids = meta
        .get("documentAdapter")
        .filter(|prior| {
            prior.get("adapterHash").and_then(|h| h.as_str()) == Some(hash.as_str())
                && prior
                    .get("fragmentIds")
                    .and_then(|v| v.as_array())
                    .map(|ids| {
                        let mut prior_ids = ids
                            .iter()
                            .filter_map(|id| id.as_str().map(String::from))
                            .collect::<Vec<_>>();
                        prior_ids.sort();
                        prior_ids == applied_sorted
                    })
                    .unwrap_or(false)
        })
        .and_then(|prior| prior.get("candidateIds"))
        .and_then(|value| value.as_array())
        .map(|ids| {
            ids.iter()
                .filter_map(|id| id.as_str().map(String::from))
                .collect::<Vec<_>>()
        });
    if let Some(candidate_ids) = prior_candidate_ids {
        tx.commit().await.map_err(AliothError::from)?;
        return Ok(crate::document_adapter::DocumentAdapterApplyResultDto {
            run_id: run_id.to_string(),
            adapter_hash: hash,
            applied,
            warnings,
            candidate_ids,
            replayed: true,
        });
    }

    let now = chrono::Utc::now().to_rfc3339();
    let file_sha256 = meta
        .pointer("/extraction/fileSha256")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let mut candidate_ids: Vec<i64> = Vec::with_capacity(applied.len());
    for field in &applied {
        let fragment_id = fragments
            .get(field.fragment_index)
            .map(|fragment| fragment.id)
            .ok_or_else(|| AliothError::Internal("adapter 片段下标越界".to_string()))?;
        let proposed = serde_json::json!({
            // `kind` = 字段目标：promote 的默认事实名直接带业务语义（如 paidAt/amount）。
            "kind": field.tgt,
            "proposedKind": "document-field",
            "docType": adapter.doc_type,
            "field": field.tgt,
            "value": field.value,
            "locator": field.locator,
            "ambiguous": field.ambiguous,
        });
        let review_required = adapter.confidence < LOW_CONFIDENCE_THRESHOLD;
        let timeline = serde_json::json!({
            "kind": "candidate-fact",
            "runId": run_id.to_string(),
            "fragmentIds": [fragment_id.to_string()],
            "proposed": proposed,
            "confidence": adapter.confidence,
            "reviewRequired": review_required,
            "reviewStatus": "pending",
            "proposer": "document-adapter/v1",
            "proposedAt": now,
        });
        let notice = format!("候选：document-field {}", field.tgt);
        let summary = proposed.to_string();
        let id = insert_candidate_fact(
            &mut *tx, run_id, file_id, &notice, &summary, &timeline, user_id,
        )
        .await?;
        let _ = common::ngac_grants::ensure_resource_oa_tx(
            &mut tx,
            &common::ngac_grants::ResourceOaSpec {
                o_name: format!("{RESOURCE_CANDIDATE_FACTS}-{id}"),
                resource_type: RESOURCE_CANDIDATE_FACTS,
                resource_id: id,
                resource_identifier: None,
                created_by: None,
                policy_class_name: None,
            },
        )
        .await;
        candidate_ids.push(id);
    }

    // 顶层 `documentAdapter`（不能被 persist_extraction 的 extraction 整块覆盖）。
    let mut root = meta.as_object().cloned().unwrap_or_default();
    root.insert(
        "documentAdapter".into(),
        serde_json::json!({
            "schema": crate::document_adapter::DOCUMENT_ADAPTER_SCHEMA,
            "adapter": adapter,
            "adapterHash": hash,
            "fileSha256": file_sha256,
            "fragmentIds": applied_fragment_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "appliedAt": now,
            "candidateIds": candidate_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "warnings": warnings.clone(),
        }),
    );
    let merged = serde_json::Value::Object(root);
    extraction_update_run_meta(&mut *tx, run_id, &merged, user_id).await?;
    tx.commit().await.map_err(AliothError::from)?;

    Ok(crate::document_adapter::DocumentAdapterApplyResultDto {
        run_id: run_id.to_string(),
        adapter_hash: hash,
        applied,
        warnings,
        candidate_ids: candidate_ids.iter().map(ToString::to_string).collect(),
        replayed: false,
    })
}

fn document_sample_text(fragments: &[crate::models::ContentFragmentDto]) -> String {
    let mut out = String::new();
    let mut budget = 8_000usize;
    for (index, fragment) in fragments.iter().enumerate() {
        if budget == 0 {
            break;
        }
        let take = fragment.text.chars().count().min(budget);
        let piece: String = fragment.text.chars().take(take).collect();
        out.push_str(&format!("[片段 {index}] {piece}\n"));
        budget -= take;
    }
    out
}

fn document_adapter_hash(
    adapter: &crate::document_adapter::DocumentAdapterDto,
) -> Result<String, AliothError> {
    use sha2::Digest;
    let bytes = serde_json::to_vec(adapter)
        .map_err(|e| AliothError::Internal(format!("adapter 序列化失败：{e}")))?;
    let mut hasher = sha2::Sha256::new();
    hasher.update(&bytes);
    Ok(hex::encode(hasher.finalize()))
}

fn run_meta_file_id(row: &sqlx::postgres::PgRow) -> Result<i64, AliothError> {
    let meta: serde_json::Value = row.try_get("meta").map_err(AliothError::from_sqlx)?;
    meta.pointer("/pipeline/fileId")
        .or_else(|| meta.pointer("/extraction/fileId"))
        .and_then(|value| value.as_str())
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or_else(|| AliothError::Internal("抽取运行 meta 缺 fileId".to_string()))
}

/// 原件回执当前文件内容 sha256（批量幂等判据；文件缺失 ⇒ None，交由 create/execute 报错）。
async fn artifact_file_sha256(
    pool: &PgPool,
    artifact_id: i64,
) -> Result<Option<String>, AliothError> {
    let Some((_, file_id)) = source_artifact_receipt(pool, artifact_id).await? else {
        return Ok(None);
    };
    let download = platform_file_service(pool)
        .download(file_id)
        .await
        .map_err(file_error)?;
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(&download.data);
    Ok(Some(hex::encode(hasher.finalize())))
}

async fn load_document_llm(pool: &PgPool) -> Result<llm::LlmService, AliothError> {
    llm::assist::load_llm_service(pool).await.map_err(|e| {
        if llm::assist::is_unconfigured(&e) {
            AliothError::BadRequest(format!(
                "{}{}",
                llm::assist::LLM_UNCONFIGURED_MARKER,
                llm::assist::visible_message(&e)
            ))
        } else {
            AliothError::Internal(e)
        }
    })
}

fn map_adapter_gen_error(e: crate::llm_adapter::AdapterGenError) -> AliothError {
    use crate::llm_adapter::AdapterGenError;
    match e {
        AdapterGenError::Unconfigured(message) => {
            AliothError::BadRequest(format!("{}{message}", llm::assist::LLM_UNCONFIGURED_MARKER))
        }
        AdapterGenError::SchemaInvalid(message) => AliothError::BadRequest(message),
        AdapterGenError::Llm(message) => {
            AliothError::Internal(format!("LLM 文档 adapter 生成失败：{message}"))
        }
    }
}

/// 批量抽取单文件结果。
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRunItem {
    pub artifact_id: String,
    pub run_id: String,
    pub status: String,
    pub replayed: bool,
}

/// 批量抽取失败项（逐文件可见，不把部分失败报成整批成功）。
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchFailureItem {
    pub artifact_id: String,
    pub reason: String,
}

/// 批量抽取跳过项（同一原件已有成功 run）。
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchSkipItem {
    pub artifact_id: String,
    pub run_id: String,
    pub reason: String,
}

/// 批量抽取回执（batchId 仅为本响应关联标识；不新增批次表）。
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchExtractionResultDto {
    pub batch_id: String,
    pub runs: Vec<BatchRunItem>,
    pub failures: Vec<BatchFailureItem>,
    pub skipped: Vec<BatchSkipItem>,
}

/// 单批上限（与 detect 的 200 cap 同口径）。
pub const MAX_BATCH_ARTIFACTS: usize = 200;

/// 批量抽取：逐 artifact 复用单 run 语义（create → execute）；并发 = 1（有界）。
///
/// 幂等：同一原件已有 `status = succeeded` 的 run ⇒ skip（不重复创建）。
/// 失败逐文件记录；只要有一项失败，调用方不得把它当整批成功（结果含 failures）。
pub async fn create_extraction_batch(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    artifact_ids: &[i64],
    name: Option<String>,
) -> Result<BatchExtractionResultDto, AliothError> {
    // 自愈必须先于任何 ext 表读（同 create/execute/promote 径）：namespace 重建后
    // `ext_cta_extract` 可能不存在，首调批量不得以「关系不存在」500 失败。
    crate::ext_schema::ensure_ext_cta_extract_schema(pool).await?;
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(pool).await?;
    let mut unique: Vec<i64> = Vec::new();
    for id in artifact_ids {
        if !unique.contains(id) {
            unique.push(*id);
        }
    }
    if unique.is_empty() {
        return Err(AliothError::BadRequest("artifactIds 不能为空".to_string()));
    }
    if unique.len() > MAX_BATCH_ARTIFACTS {
        return Err(AliothError::BadRequest(format!(
            "artifactIds 超过上限 {MAX_BATCH_ARTIFACTS}"
        )));
    }
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_EXTRACTION_RUNS,
        0,
        "create",
        standalone,
    )
    .await?;

    let batch_id = format!("XB-{}-{}", user_id, chrono::Utc::now().timestamp_millis());
    let mut runs = Vec::new();
    let mut failures = Vec::new();
    let mut skipped = Vec::new();
    for artifact_id in unique {
        if let Some((run_id, prior_sha)) = succeeded_run_for_artifact(pool, artifact_id).await? {
            // delta 判据 = (artifact id, file sha256)；仅同内容才 skip，文件换版须重抽。
            if !prior_sha.is_empty() {
                if let Some(current_sha) = artifact_file_sha256(pool, artifact_id).await? {
                    if current_sha.eq_ignore_ascii_case(prior_sha.trim()) {
                        skipped.push(BatchSkipItem {
                            artifact_id: artifact_id.to_string(),
                            run_id: run_id.to_string(),
                            reason: format!("同内容哈希跳过 sha256={current_sha}"),
                        });
                        continue;
                    }
                }
            }
        }
        let run = match create_extraction_run(pool, user_id, standalone, artifact_id, name.clone())
            .await
        {
            Ok(run) => run,
            Err(e) => {
                failures.push(BatchFailureItem {
                    artifact_id: artifact_id.to_string(),
                    reason: bounded_command_error(e).to_string(),
                });
                continue;
            }
        };
        let run_id = run.id;
        match execute_extraction_run(pool, user_id, standalone, run_id).await {
            Ok(summary) => runs.push(BatchRunItem {
                artifact_id: artifact_id.to_string(),
                run_id: run_id.to_string(),
                status: summary.status,
                replayed: summary.replayed,
            }),
            Err(e) => failures.push(BatchFailureItem {
                artifact_id: artifact_id.to_string(),
                reason: bounded_command_error(e).to_string(),
            }),
        }
    }
    Ok(BatchExtractionResultDto {
        batch_id,
        runs,
        failures,
        skipped,
    })
}

/// 人工晋级：候选 → 正式事实（必经 Task 1 `materialize_exchange_fact`）。
///
/// 幂等键 `CAND-CF{id}`：同 candidate 重放返回既有事实；已晋级候选重复晋级 ⇒ 409
/// （消息携带既有 factId，可审计）。低置信（<0.8）必须显式 `acknowledgeLowConfidence`。
pub async fn promote_candidate(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    candidate_id: i64,
    req: PromoteCandidateRequest,
) -> Result<PromoteCandidateResult, AliothError> {
    crate::ext_schema::ensure_ext_cta_extract_schema(pool).await?;
    let row = candidate_fact_row(pool, candidate_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("candidate_facts {candidate_id} 不存在")))?;
    // 可见性（404 优先于状态：不泄露候选存在性）。
    ensure_ext_visible(
        pool,
        user_id,
        RESOURCE_CANDIDATE_FACTS,
        ExtRowTable::Candidate,
        candidate_id,
    )
    .await?;
    let dto = candidate_dto_from_row(&row)?;
    if dto.review_status != "pending" {
        if let Some(fact_id) = dto.fact_id {
            return Err(AliothError::Conflict(format!(
                "候选已晋级：正式事实 {fact_id} 已存在（重放不产生重复事实）"
            )));
        }
        return Err(AliothError::Conflict(format!(
            "候选复核状态为 {}（仅 pending 可晋级）",
            dto.review_status
        )));
    }
    // 授权实际读写集：候选 update（ext 行门）+ 正式事实 create（canonical 写径资源键 0 哨兵）。
    require_ext_row_update(
        pool,
        user_id,
        RESOURCE_CANDIDATE_FACTS,
        ExtRowTable::Candidate,
        candidate_id,
        standalone,
    )
    .await?;
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_INGEST_RECORDS,
        0,
        "create",
        standalone,
    )
    .await?;

    // 低置信复核门禁（显式可见；确认后放行）。
    if dto.review_required && !req.acknowledge_low_confidence {
        return Err(AliothError::BadRequest(format!(
            "候选置信度 {} 低于阈值 {LOW_CONFIDENCE_THRESHOLD}：低置信候选 MUST 经人工确认\
             （请求需 acknowledgeLowConfidence=true）",
            dto.confidence
        )));
    }
    let input = promote_input(candidate_id, &dto, &req)?;
    let fact_id = promote_canonical_fact(pool, input, user_id).await?;
    mark_candidate_promoted(pool, candidate_id, fact_id, user_id).await?;
    Ok(PromoteCandidateResult {
        candidate_id,
        fact_id,
    })
}

/// 晋级输入校验与装配（4xx 早于任何写；金额真值 Decimal 解析失败 ⇒ 400）。
fn promote_input(
    candidate_id: i64,
    dto: &CandidateFactDto,
    req: &PromoteCandidateRequest,
) -> Result<crate::canonical_fact::CanonicalFactInput, AliothError> {
    use chrono::NaiveDate;
    if req.occurred_on.trim().is_empty() {
        return Err(AliothError::BadRequest(
            "晋级缺少 occurredOn（YYYY-MM-DD）".into(),
        ));
    }
    NaiveDate::parse_from_str(req.occurred_on.trim(), "%Y-%m-%d").map_err(|_| {
        AliothError::BadRequest(format!(
            "晋级 occurredOn 非法 \"{}\"（期望 YYYY-MM-DD）",
            req.occurred_on
        ))
    })?;
    if req.steps.is_empty() {
        return Err(AliothError::BadRequest(
            "晋级缺少 timeline 步骤（空交易不可晋级）".into(),
        ));
    }
    let leaf = req
        .leaf
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AliothError::BadRequest(
                "晋级缺少 leaf（CTA-MODEL-004：bank/cash/channel 或 orde-consult/manual/payment/retail/storage/traffic、order-after-sales）"
                    .into(),
            )
        })?;
    if crate::canonical_fact::statement_table(leaf).is_none() {
        return Err(AliothError::BadRequest(format!(
            "未知 leaf \"{leaf}\"：CTA-MODEL-004 白名单仅模型真叶（流水三叶 + 订单七叶；父表不可写）"
        )));
    }
    // 人工声明的业务事实编码（可选）：校验后直入 CanonicalFactInput.code；
    // 缺省 = `CAND-CF{id}` 幂等键（既有行为不变）。
    let canonical_code = match req.canonical_code.as_deref() {
        None => format!("CAND-CF{candidate_id}"),
        Some(declared) => {
            let trimmed = declared.trim();
            let valid = (1..=64).contains(&trimmed.chars().count())
                && trimmed
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            if !valid {
                return Err(AliothError::BadRequest(format!(
                    "晋级 canonicalCode 非法 \"{declared}\"（1..=64 字符，仅 [A-Za-z0-9_-]）"
                )));
            }
            trimmed.to_string()
        }
    };
    let mut steps = Vec::with_capacity(req.steps.len());
    for (index, step) in req.steps.iter().enumerate() {
        let amount = match &step.amount {
            None => None,
            Some(raw) => Some(Decimal::from_str_exact(raw.trim()).map_err(|_| {
                AliothError::BadRequest(format!(
                    "晋级 steps[{index}].amount 非法 \"{raw}\"（期望十进制真值）"
                ))
            })?),
        };
        let direction = step.direction.as_deref().map(str::trim);
        if amount.is_some() && !matches!(direction, Some("in") | Some("out")) {
            return Err(AliothError::BadRequest(format!(
                "晋级 steps[{index}].direction 必填 in/out（金额方向）"
            )));
        }
        steps.push(crate::canonical_fact::CanonicalStepInput {
            at: step.at.clone(),
            step: step.step,
            label: step.label.clone(),
            amount,
            direction: direction.map(str::to_string),
        });
    }
    Ok(crate::canonical_fact::CanonicalFactInput {
        code: canonical_code,
        name: req.name.clone().unwrap_or_else(|| {
            dto.proposed["kind"]
                .as_str()
                .unwrap_or("候选事实")
                .to_string()
        }),
        comments: req.comments.clone().or_else(|| Some(dto.proposer.clone())),
        occurred_on: req.occurred_on.trim().to_string(),
        leaf: leaf.to_string(),
        place_id: req.place_id,
        subject_id: req.subject_id,
        account_id: req.account_id,
        bill_id: req.bill_id,
        steps,
    })
}
