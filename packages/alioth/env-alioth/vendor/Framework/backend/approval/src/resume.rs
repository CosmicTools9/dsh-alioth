//! 挂起型节点 run/resume 两阶段执行协议（add-flow-node-run-resume-protocol）。
//!
//! 协议三面：
//! 1. **节点执行类型注册表**（[`node_execution_kind`]）——即推型/挂起型声明单源；
//!    发布白名单（[`PUBLISHED_NODE_TYPES`]）成员 MUST 已声明执行类型，未声明
//!    类型 MUST NOT 进入白名单（publish 校验 fail-closed）。
//! 2. **挂起 job 记录 typed 域**（[`SuspendJobsMeta`]）——承载于既有执行行/
//!    操作行 meta jsonb 的 `jobs` 键，带版本键 `v`；未知版本 fail-loud。
//!    MUST NOT 新建物理表（isahl 结构变更唯一通道 = Meta 模型中心）。
//! 3. **统一 resume 入口**（[`resume_flow_from_event`]）——外部事件（子流程
//!    终局、人工提交、并行分支完成、定时到期）经单一入口定位 job 记录、
//!    幂等登记、分发既有续推实现；节点类型 MUST NOT 私建旁路续推通道。

use common::error::AliothError as ApiError;
use common::event_bus::DomainEventBus;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::sync::Arc;

// ============================================================
// 节点执行类型注册表（单源）
// ============================================================

/// 节点执行类型：即推型（run 单阶段，执行完成直接续推后继）与挂起型
/// （run + resume 两阶段，推进至挂起点持久化状态后停驻，外部事件续推）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeExecutionKind {
    /// 即推型：仅 run（执行完成直接续推，不落挂起 job 记录）
    Inline,
    /// 挂起型：run + resume（挂起时持久化挂起状态，外部事件经统一 resume 入口续推）
    Suspendable,
}

/// 发布白名单（原 handlers/publish.rs ALLOWED_NODE_TYPES，收编至本注册表单源：
/// 白名单成员与执行类型声明结构绑定——新节点类型接入 MUST 同批登记）。
pub const PUBLISHED_NODE_TYPES: &[&str] = &[
    "start",
    "end",
    "approve",
    "approval",
    "oper-approve",
    "review",
    "action",
    "vote",
    "decision",
    "condition",
    "cc",
    "parallel",
    "branch",
    "gate",
    "loop",
    "subflow",
    "delay",
    // 契约驱动操作节点（add-framework-operation-contracts M1）：执行 = 注册执行体，
    // 完成即续推（即推型）；需确认/事件型由操作载体的 operationPending 状态停驻，
    // 经用户确认通道/领域事件续推（MUST NOT 由自动节点伪造确认）。
    "operation",
];

/// 节点执行类型声明（单源判据）。返回 `None` = 类型未声明 ⇒ 发布校验拒绝。
///
/// 归类依据（现行语义）：
/// - 挂起型：人工词汇（oper-approve/approve=历史词汇，pending 实例行停驻）、
///   branch（joinRule 等待入边源集合）、loop（游标迭代停驻）、
///   subflow（wait=true 停驻父流程）、delay（TimerFired 到期续推）；
/// - 即推型：start/end/cc/condition/decision/gate（执行完成即续推；
///   parallel 扇出本身即推，汇聚等待由下游 branch 承担）。
pub fn node_execution_kind(node_type: &str) -> Option<NodeExecutionKind> {
    match node_type {
        "approve" | "approval" | "oper-approve" | "review" | "action" | "vote" | "branch"
        | "loop" | "subflow" | "delay" => Some(NodeExecutionKind::Suspendable),
        "start" | "end" | "cc" | "condition" | "decision" | "gate" | "parallel" => {
            Some(NodeExecutionKind::Inline)
        }
        // 契约驱动操作节点：同步执行后即推；需确认/事件挂起由载体行状态停驻
        "operation" => Some(NodeExecutionKind::Inline),
        _ => None,
    }
}

// ============================================================
// 挂起 job 记录 typed 域（meta.jobs，版本化）
// ============================================================

/// job 记录域 meta 键（执行行/操作行 meta jsonb 内）。
pub const SUSPEND_JOBS_META_KEY: &str = "jobs";
/// 当前支持的记录结构版本；解析到更高版本 MUST fail-loud。
pub const SUSPEND_JOBS_META_VERSION: u32 = 1;

/// 挂起 job 记录域（meta `jobs` 键的 typed 形态）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SuspendJobsMeta {
    /// 记录结构版本（未知版本 fail-loud，MUST NOT 猜测降级）
    pub v: u32,
    /// 各挂起点的 job 记录
    #[serde(default)]
    pub jobs: Vec<SuspendJob>,
    /// 已处理续推事件键（幂等判据：同键重复投递 MUST NOT 二次推进）
    #[serde(default, rename = "processedEvents")]
    pub processed_events: Vec<String>,
}

/// 单个挂起点的 job 记录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SuspendJob {
    /// 挂起节点类型（MUST 在 [`node_execution_kind`] 注册表声明为挂起型）
    #[serde(rename = "nodeType")]
    pub node_type: String,
    /// 挂起形态（决定 resume 分发语义）
    pub kind: SuspendKind,
    /// 挂起时间（RFC3339，可选——由 run 相写入）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspended_at: Option<String>,
    /// 到期时间（RFC3339；kind=event 承载——delay 节点 run 相写入，扫描器判定）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_at: Option<String>,
    /// 关联流程 id（delay resume 扇出后继用）
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub flow_id: Option<i64>,
    /// 关联模板节点 id
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub node_id: Option<i64>,
}

/// 挂起形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuspendKind {
    /// 人工节点（pending 实例行承载挂起态，job 记录作协议对账面）
    Human,
    /// 子流程 wait（父执行行停驻，SubflowEnded 事件续推）
    SubflowWait,
    /// branch 汇聚（入边源集合 / 槽位聚合等待）
    Join,
    /// loop 迭代（游标停驻）
    Loop,
    /// 通用事件等待（定时/延时/外部信号——预留给后续节点类型）
    Event,
}

/// job 记录域解析错误（fail-loud 面）。
#[derive(Debug, thiserror::Error)]
pub enum ResumeError {
    #[error(
        "suspend job 记录版本未知: v={0}（当前支持 v<={max}）——fail-loud，MUST NOT 猜测降级",
        max = SUSPEND_JOBS_META_VERSION
    )]
    UnknownVersion(u32),
    #[error("suspend job 记录结构非法: {0}")]
    Malformed(String),
    #[error("汇聚槽位 branchIndex {index} 越界（expected={expected}）")]
    SlotOutOfRange { index: usize, expected: usize },
}

impl From<ResumeError> for ApiError {
    fn from(e: ResumeError) -> Self {
        ApiError::Database(e.to_string())
    }
}

/// 从 meta jsonb 解析挂起 job 记录域。
///
/// 域缺失（含 meta 本身缺失）= `Ok(None)`（legacy 行无记录，直推语义）；
/// 域存在但版本未知/结构非法 = `Err`（fail-loud）。
pub fn parse_suspend_jobs(
    meta: Option<&serde_json::Value>,
) -> Result<Option<SuspendJobsMeta>, ResumeError> {
    let Some(meta) = meta else {
        return Ok(None);
    };
    let Some(domain) = meta.get(SUSPEND_JOBS_META_KEY) else {
        return Ok(None);
    };
    if domain.is_null() {
        return Ok(None);
    }
    let parsed: SuspendJobsMeta = serde_json::from_value(domain.clone())
        .map_err(|e| ResumeError::Malformed(e.to_string()))?;
    if parsed.v > SUSPEND_JOBS_META_VERSION {
        return Err(ResumeError::UnknownVersion(parsed.v));
    }
    if parsed.v == 0 {
        return Err(ResumeError::Malformed("版本键 v=0 非法".into()));
    }
    Ok(Some(parsed))
}

/// 在 run 相为挂起点创建/确保 job 记录（幂等：同节点类型已有记录则跳过）。
/// 供新挂起型节点类型的 run 相调用；返回 `true` = 本次新建。
pub fn ensure_suspend_job(
    meta: &mut serde_json::Value,
    node_type: &str,
    kind: SuspendKind,
    suspended_at: Option<String>,
) -> Result<bool, ResumeError> {
    if node_execution_kind(node_type) != Some(NodeExecutionKind::Suspendable) {
        return Err(ResumeError::Malformed(format!(
            "节点类型 '{node_type}' 未声明为挂起型，MUST NOT 落 job 记录"
        )));
    }
    let obj = meta
        .as_object_mut()
        .ok_or_else(|| ResumeError::Malformed("meta 不是 jsonb object".into()))?;
    let domain = obj.entry(SUSPEND_JOBS_META_KEY).or_insert_with(
        || serde_json::json!({ "v": SUSPEND_JOBS_META_VERSION, "jobs": [], "processedEvents": [] }),
    );
    let parsed: SuspendJobsMeta = serde_json::from_value(domain.clone())
        .map_err(|e| ResumeError::Malformed(e.to_string()))?;
    if parsed.v > SUSPEND_JOBS_META_VERSION {
        return Err(ResumeError::UnknownVersion(parsed.v));
    }
    if parsed.jobs.iter().any(|j| j.node_type == node_type) {
        return Ok(false);
    }
    let mut updated = parsed;
    updated.jobs.push(SuspendJob {
        node_type: node_type.to_string(),
        kind,
        suspended_at,
        resume_at: None,
        flow_id: None,
        node_id: None,
    });
    *domain = serde_json::to_value(updated).map_err(|e| ResumeError::Malformed(e.to_string()))?;
    Ok(true)
}

// ============================================================
// 并行/branch 汇聚槽位原语（branchIndex = node.next 数组下标）
// ============================================================

/// 汇聚规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinRule {
    /// 全部：所有槽位完成才汇聚
    All,
    /// 任一：任一槽位完成即汇聚
    Any,
}

/// 汇聚槽位状态（branchIndex = `node.next` 数组下标；持久于 job 记录
/// `slots`，汇聚判定在槽位数组上进行，未达分支 MUST 可归因）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JoinSlots {
    pub rule: JoinRule,
    /// 期望槽位数 = 节点出边数（node.next 数组长度）
    pub expected: usize,
    /// 各槽位完成态（下标 = branchIndex）
    pub completed: Vec<bool>,
}

impl JoinSlots {
    pub fn new(rule: JoinRule, expected: usize) -> Self {
        Self {
            rule,
            expected,
            completed: vec![false; expected],
        }
    }

    /// 记录分支槽位完成。branchIndex 越界 = Err（fail-loud，MUST NOT 静默忽略）。
    pub fn record_slot(&mut self, branch_index: usize) -> Result<(), ResumeError> {
        let slot = self
            .completed
            .get_mut(branch_index)
            .ok_or(ResumeError::SlotOutOfRange {
                index: branch_index,
                expected: self.expected,
            })?;
        *slot = true;
        Ok(())
    }

    /// 汇聚是否满足（全部 = 无未达槽位；任一 = 至少一个完成）。
    pub fn satisfied(&self) -> bool {
        match self.rule {
            JoinRule::All => self.completed.iter().all(|c| *c),
            JoinRule::Any => self.completed.iter().any(|c| *c),
        }
    }

    /// 未达槽位归因（审计面：指出哪些分支未达）。
    pub fn pending_slots(&self) -> Vec<usize> {
        self.completed
            .iter()
            .enumerate()
            .filter(|(_, c)| !**c)
            .map(|(i, _)| i)
            .collect()
    }
}

// ============================================================
// 续推事件与统一 resume 入口
// ============================================================

/// 续推事件载荷——统一 resume 入口的唯一事件形态。
#[derive(Debug, Clone)]
pub enum ResumeEvent {
    /// 子流程终局（wait=true 父流程续推；child_flow_id = 子流程模板 id）
    SubflowEnded {
        child_flow_id: i64,
        entity: Option<(String, i64)>,
    },
    /// 人工节点提交（实例 id；人工路径现行幂等由 pending 实例状态守卫承担，
    /// 本入口作统一分发面，v1 不在人工实例行上落 job 记录）
    HumanSubmitted { instance_id: i64, actor: i64 },
    /// 定时/延时到期（gate 操作行 job 记录承载——delay 节点；到期扫描器投递）
    TimerFired { gate_operation_id: i64 },
}

impl ResumeEvent {
    /// 事件类型名（审计归因面）。
    pub fn kind_name(&self) -> &'static str {
        match self {
            ResumeEvent::SubflowEnded { .. } => "subflow_ended",
            ResumeEvent::HumanSubmitted { .. } => "human_submitted",
            ResumeEvent::TimerFired { .. } => "timer_fired",
        }
    }
}

/// resume 入口处置结果（供审计与调用方区分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeOutcome {
    /// 本次调用完成续推
    Advanced,
    /// 重复投递（事件键已登记），MUST NOT 二次推进
    AlreadyProcessed,
    /// 无协议 job 记录（legacy 行 / 顶层流程），按既有语义直推
    Delegated,
}

/// 统一 resume 入口（Requirement: unified-resume-entry 单源）：
/// 事件 → 定位 job 记录（执行行）→ 幂等登记 → 分发既有续推实现。
pub async fn resume_flow_from_event(
    pool: &PgPool,
    event: ResumeEvent,
    bus: Option<&Arc<dyn DomainEventBus>>,
) -> Result<ResumeOutcome, ApiError> {
    match event {
        ResumeEvent::SubflowEnded {
            child_flow_id,
            entity,
        } => resume_subflow_ended(pool, child_flow_id, entity, bus).await,
        ResumeEvent::HumanSubmitted { instance_id, actor } => {
            // BoxFuture 打破静态递归环（advance_flow 自动节点链可回到 end 臂
            // → 本入口；同 advance.rs subflow 臂 E0733 处理）。
            Box::pin(crate::advance::advance_flow(pool, instance_id, actor, bus)).await?;
            Ok(ResumeOutcome::Advanced)
        }
        ResumeEvent::TimerFired { gate_operation_id } => {
            resume_delay_fired(pool, gate_operation_id, bus).await
        }
    }
}

/// TimerFired 事件处置（delay 节点）：定位 gate 操作行 → fail-loud 解析 job 记录域
/// → 条件 UPDATE 原子幂等登记 → 按 job 记录的 flow_id/node_id 扇出后继
/// （`advance::process_node_advancement` 以 delay 节点为起点推进其后继链，
/// 与 loop 兜底 / subflow wait 续推同款调用形态）。
async fn resume_delay_fired(
    pool: &PgPool,
    gate_operation_id: i64,
    bus: Option<&Arc<dyn DomainEventBus>>,
) -> Result<ResumeOutcome, ApiError> {
    let row: Option<(Option<serde_json::Value>, Option<i64>, Option<i64>)> = sqlx::query_as(
        r#"SELECT meta, (meta->'jobs'->'jobs'->0->>'flowId')::bigint,
                  (meta->'jobs'->'jobs'->0->>'nodeId')::bigint
           FROM isahl.zc_id_operation
           WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(gate_operation_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    let Some((meta, flow_id, node_id)) = row else {
        // gate 操作行不存在（已清理）⇒ 视为已处置（幂等语义）
        common::telemetry::warn!(
            "resume entry: timer_fired gate_operation_id={gate_operation_id} 行缺失 — skip"
        );
        return Ok(ResumeOutcome::Delegated);
    };
    parse_suspend_jobs(meta.as_ref())?;
    let event_key = format!("delay-resume:{gate_operation_id}");
    let claimed = claim_event_on_operation_row(pool, gate_operation_id, &event_key).await?;
    if !claimed {
        common::telemetry::info!(
            "resume entry: event={event_key} already processed — skip（幂等，MUST NOT 二次推进）"
        );
        return Ok(ResumeOutcome::AlreadyProcessed);
    }
    let (Some(flow_id), Some(node_id)) = (flow_id, node_id) else {
        return Err(ApiError::Database(format!(
            "delay job 记录缺 flowId/nodeId（gate_operation_id={gate_operation_id}）——fail-loud"
        )));
    };
    common::telemetry::info!(
        "resume entry: event={event_key} gate_operation_id={gate_operation_id} outcome=dispatch（TimerFired → 扇出 flow={flow_id} node={node_id} 后继）"
    );
    // BoxFuture 打破静态递归环（process_node_advancement → end 臂 → 本入口）。
    Box::pin(crate::advance::process_node_advancement(
        pool,
        flow_id,
        node_id,
        &crate::advance::AdvanceCtx {
            initiator: common::SYSTEM_USER_ID,
            trigger: common::SYSTEM_USER_ID,
            prev_instance: None,
            comments: None,
            entity: None,
            bus,
        },
        None,
    ))
    .await?;
    Ok(ResumeOutcome::Advanced)
}

/// delay 节点 run 相：gate 操作行落 TimerFired job 记录（resume_at = now + seconds）。
/// 由 advance.rs delay 臂调用（gate 操作行由调用方先行创建）。
pub async fn delay_node_suspend(
    pool: &PgPool,
    gate_operation_id: i64,
    flow_id: i64,
    node_id: i64,
    delay_seconds: i64,
) -> Result<(), ApiError> {
    use chrono::Utc;
    let resume_at = (Utc::now() + chrono::Duration::seconds(delay_seconds)).to_rfc3339();
    let meta: Option<serde_json::Value> = sqlx::query_scalar::<_, Option<serde_json::Value>>(
        r#"SELECT meta FROM isahl.zc_id_operation WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(gate_operation_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?
    .flatten();
    let mut meta = meta.unwrap_or_else(|| serde_json::json!({}));
    ensure_suspend_job(&mut meta, "delay", SuspendKind::Event, None)?;
    // 补 event 承载字段（resume_at / flowId / nodeId）
    if let Some(domain) = meta
        .get_mut(SUSPEND_JOBS_META_KEY)
        .and_then(|d| d.as_object_mut())
    {
        if let Some(jobs) = domain.get_mut("jobs").and_then(|j| j.as_array_mut()) {
            for job in jobs.iter_mut() {
                if job.get("nodeType").and_then(|v| v.as_str()) == Some("delay") {
                    job["resumeAt"] = serde_json::json!(resume_at);
                    job["flowId"] = serde_json::json!(flow_id);
                    job["nodeId"] = serde_json::json!(node_id);
                }
            }
        }
    }
    sqlx::query(
        r#"UPDATE isahl.zc_id_operation SET meta = $2::jsonb WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(gate_operation_id)
    .bind(meta.to_string())
    .execute(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    common::telemetry::info!(
        "delay node suspended: gate_operation_id={gate_operation_id} flow={flow_id} node={node_id} resume_at={resume_at}"
    );
    Ok(())
}

/// 操作行（zc_id_operation）上的原子幂等登记：同 [`claim_event_on_exec_row`]，
/// 载体表不同（delay 的 job 记录承载于 gate 操作行）。
async fn claim_event_on_operation_row(
    pool: &PgPool,
    operation_id: i64,
    event_key: &str,
) -> Result<bool, ApiError> {
    let meta: Option<serde_json::Value> = sqlx::query_scalar::<_, Option<serde_json::Value>>(
        r#"SELECT meta FROM isahl.zc_id_operation
           WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(operation_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?
    .flatten();
    parse_suspend_jobs(meta.as_ref())?;

    let claimed = sqlx::query(
        r#"UPDATE isahl.zc_id_operation
           SET meta = jsonb_set(
                 COALESCE(meta, '{}'::jsonb),
                 '{jobs}',
                 jsonb_build_object(
                   'v', $3,
                   'jobs', COALESCE(meta->'jobs'->'jobs', '[]'::jsonb),
                   'processedEvents',
                     COALESCE(meta->'jobs'->'processedEvents', '[]'::jsonb) || to_jsonb($2::text)
                 ),
                 true)
           WHERE id = $1 AND deleted_at IS NULL
             AND (meta->'jobs'->>'v' IS NULL OR (meta->'jobs'->>'v')::int = $3)
             AND NOT COALESCE(meta->'jobs'->'processedEvents', '[]'::jsonb) ? $2"#,
    )
    .bind(operation_id)
    .bind(event_key)
    .bind(i32::try_from(SUSPEND_JOBS_META_VERSION).unwrap_or(1))
    .execute(pool)
    .await;
    match claimed {
        Ok(n) => Ok(n.rows_affected() > 0),
        Err(e) => Err(ApiError::Database(e.to_string())),
    }
}

/// SubflowEnded 事件处置：定位未 ended 的子流程执行行 → fail-loud 解析
/// job 记录域 → 条件 UPDATE 原子幂等登记 → 委托 [`advance::resume_parent_flow`]
/// （现行 ended 旗标重入防线保持不变，本入口在其上追加协议登记与审计归因）。
async fn resume_subflow_ended(
    pool: &PgPool,
    child_flow_id: i64,
    entity: Option<(String, i64)>,
    bus: Option<&Arc<dyn DomainEventBus>>,
) -> Result<ResumeOutcome, ApiError> {
    let Some((exec_row_id, _)) =
        crate::advance::find_wait_parent_exec_row(pool, child_flow_id, entity.as_ref()).await?
    else {
        // 无 wait 候选（顶层流程 end / 非 wait 子流程）⇒ 直推语义（原样）
        return Ok(ResumeOutcome::Delegated);
    };
    let event_key = format!("subflow-ended:{child_flow_id}:{exec_row_id}");
    let claimed = claim_event_on_exec_row(pool, exec_row_id, &event_key).await?;
    if !claimed {
        common::telemetry::info!(
            "resume entry: event={event_key} already processed — skip（幂等，MUST NOT 二次推进）"
        );
        return Ok(ResumeOutcome::AlreadyProcessed);
    }
    common::telemetry::info!(
        "resume entry: event={event_key} target_row={exec_row_id} outcome=dispatch（SubflowEnded → resume_parent_flow）"
    );
    // BoxFuture 打破静态递归环（resume_parent_flow → process_node_advancement
    // → end 臂 → 本入口；同 advance.rs subflow 臂 E0733 处理）。
    Box::pin(crate::advance::resume_parent_flow(
        pool,
        child_flow_id,
        entity.as_ref(),
        bus,
    ))
    .await?;
    Ok(ResumeOutcome::Advanced)
}

/// 执行行上的原子幂等登记：仅当事件键未出现且域版本受支持时追加
/// processedEvents；返回 `true` = 首次登记（获得推进权）。
///
/// fail-loud 前置：登记前先解析既有域，版本未知/结构非法即 Err（不静默改写）。
async fn claim_event_on_exec_row(
    pool: &PgPool,
    exec_row_id: i64,
    event_key: &str,
) -> Result<bool, ApiError> {
    let meta: Option<serde_json::Value> = sqlx::query_scalar(
        r#"SELECT meta FROM isahl."zc_id_proc-approve"
           WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(exec_row_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    parse_suspend_jobs(meta.as_ref())?;

    let claimed = sqlx::query(
        r#"UPDATE isahl."zc_id_proc-approve"
           SET meta = jsonb_set(
                 COALESCE(meta, '{}'::jsonb),
                 '{jobs}',
                 jsonb_build_object(
                   'v', $3,
                   'jobs', COALESCE(meta->'jobs'->'jobs', '[]'::jsonb),
                   'processedEvents',
                     COALESCE(meta->'jobs'->'processedEvents', '[]'::jsonb) || to_jsonb($2::text)
                 ),
                 true)
           WHERE id = $1 AND deleted_at IS NULL
             AND (meta->'jobs'->>'v' IS NULL OR (meta->'jobs'->>'v')::int = $3)
             AND NOT COALESCE(meta->'jobs'->'processedEvents', '[]'::jsonb) ? $2"#,
    )
    .bind(exec_row_id)
    .bind(event_key)
    .bind(i32::try_from(SUSPEND_JOBS_META_VERSION).unwrap_or(1))
    .execute(pool)
    .await;
    match claimed {
        Ok(n) => Ok(n.rows_affected() > 0),
        Err(e) => Err(ApiError::Database(e.to_string())),
    }
}

// ============================================================
// 单元测试（纯协议面）
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_published_node_type_has_declared_execution_kind() {
        for t in PUBLISHED_NODE_TYPES {
            assert!(
                node_execution_kind(t).is_some(),
                "发布白名单类型 '{t}' 未声明执行类型——违反 Requirement: suspend-node-two-phase-protocol"
            );
        }
    }

    #[test]
    fn human_and_join_forms_are_suspendable() {
        for t in [
            "oper-approve",
            "approve",
            "vote",
            "branch",
            "loop",
            "subflow",
        ] {
            assert_eq!(node_execution_kind(t), Some(NodeExecutionKind::Suspendable));
        }
        for t in [
            "start",
            "end",
            "cc",
            "condition",
            "decision",
            "gate",
            "parallel",
        ] {
            assert_eq!(node_execution_kind(t), Some(NodeExecutionKind::Inline));
        }
        assert_eq!(
            node_execution_kind("delay"),
            Some(NodeExecutionKind::Suspendable),
            "delay 节点（TimerFired 事件等待）"
        );
        assert_eq!(
            node_execution_kind("unknown-type"),
            None,
            "未声明类型 MUST 拒绝"
        );
    }

    #[test]
    fn parse_jobs_missing_domain_is_none() {
        assert_eq!(parse_suspend_jobs(None).unwrap(), None);
        assert_eq!(
            parse_suspend_jobs(Some(&serde_json::json!({}))).unwrap(),
            None
        );
        assert_eq!(
            parse_suspend_jobs(Some(&serde_json::json!({ "jobs": null }))).unwrap(),
            None
        );
    }

    #[test]
    fn parse_jobs_v1_ok() {
        let meta = serde_json::json!({ "jobs": { "v": 1, "jobs": [ { "nodeType": "subflow", "kind": "subflow_wait" } ], "processedEvents": ["k1"] } });
        let parsed = parse_suspend_jobs(Some(&meta)).unwrap().unwrap();
        assert_eq!(parsed.v, 1);
        assert_eq!(parsed.jobs.len(), 1);
        assert_eq!(parsed.jobs[0].kind, SuspendKind::SubflowWait);
        assert_eq!(parsed.processed_events, vec!["k1".to_string()]);
    }

    #[test]
    fn parse_jobs_unknown_version_fails_loud() {
        let meta = serde_json::json!({ "jobs": { "v": 99, "jobs": [], "processedEvents": [] } });
        let err = parse_suspend_jobs(Some(&meta)).unwrap_err();
        assert!(matches!(err, ResumeError::UnknownVersion(99)));
    }

    #[test]
    fn parse_jobs_malformed_fails_loud() {
        let meta = serde_json::json!({ "jobs": { "v": 1, "jobs": "not-an-array" } });
        assert!(matches!(
            parse_suspend_jobs(Some(&meta)).unwrap_err(),
            ResumeError::Malformed(_)
        ));
    }

    #[test]
    fn ensure_suspend_job_is_idempotent_and_rejects_inline_types() {
        let mut meta = serde_json::json!({});
        assert!(ensure_suspend_job(&mut meta, "subflow", SuspendKind::SubflowWait, None).unwrap());
        assert!(!ensure_suspend_job(&mut meta, "subflow", SuspendKind::SubflowWait, None).unwrap());
        let parsed = parse_suspend_jobs(Some(&meta)).unwrap().unwrap();
        assert_eq!(parsed.jobs.len(), 1);
        let mut inline_meta = serde_json::json!({});
        assert!(ensure_suspend_job(&mut inline_meta, "cc", SuspendKind::Event, None).is_err());
    }

    #[test]
    fn join_slots_all_and_any_attribution() {
        let mut all = JoinSlots::new(JoinRule::All, 3);
        assert!(!all.satisfied());
        assert_eq!(all.pending_slots(), vec![0, 1, 2]);
        all.record_slot(0).unwrap();
        all.record_slot(2).unwrap();
        assert!(!all.satisfied(), "全部语义：槽位 1 未达 ⇒ 不汇聚");
        assert_eq!(all.pending_slots(), vec![1], "未达分支 MUST 可归因到槽位");
        all.record_slot(1).unwrap();
        assert!(all.satisfied());

        let mut any = JoinSlots::new(JoinRule::Any, 3);
        any.record_slot(1).unwrap();
        assert!(any.satisfied(), "任一语义：任一槽位完成即汇聚");
    }

    #[test]
    fn join_slot_out_of_range_fails_loud() {
        let mut slots = JoinSlots::new(JoinRule::All, 2);
        let err = slots.record_slot(5).unwrap_err();
        assert!(matches!(
            err,
            ResumeError::SlotOutOfRange {
                index: 5,
                expected: 2
            }
        ));
    }
}
