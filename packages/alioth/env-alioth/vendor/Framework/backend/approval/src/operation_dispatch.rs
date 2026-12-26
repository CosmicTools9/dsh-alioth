//! 契约驱动操作节点的运行期分发（单一分发面）。
//!
//! 职责边界：
//! - 契约解析：**已发布快照优先**（版本化，运行期不跟随 `contracts.json` 漂移），
//!   快照缺失（legacy 图）才回落到当前 NS 装载的 [`OperationCatalog`]；
//! - 绑定解析：`inputBindings` 从流程上下文 / 上游输出 / 常量取值；
//!   `targetRefs` 与 `pathBindings` **独立解析**（不混入普通 DTO 字段）；
//! - 确认门：契约声明 `confirmation=explicit` 或当前安全策略更严格时，
//!   MUST 取得本次执行确认（只能来自用户确认通道，图 JSON / LLM 不可提供）；
//! - 执行：只经组合根注册的执行体（[`OperationExecutionRegistry`]），
//!   事件型操作不调用执行体，按领域事件挂起（不伪造结果）；
//! - 输出：按契约输出字段校验后投影为下游别名（`outputBindings`），
//!   缺失即失败（MUST NOT 静默伪造空结果）；
//! - 失败：返回携带审计码的 [`OperationDispatchError`]，由引擎写错误分支审计并安全停驻。
//!
//! 本模块不做动态代码加载、不发 HTTP、不新增 `isahl` 表列。

use crate::operation_contract::{
    content_fingerprint, validate_required_payload, OperationCatalog, OperationConfirmation,
    OperationContract, OperationExecutionContext, OperationExecutionError,
    OperationExecutionRegistry, OperationSnapshot, OPERATION_NODE_TYPE,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::borrow::Cow;

// ============================================================
// 节点配置（设计器只保存引用与映射）
// ============================================================

/// 节点内的操作引用键。
pub const OPERATION_REF_KEY: &str = "operationRef";

/// 输入绑定来源（`inputBindings[<inputField>]`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "camelCase")]
pub enum InputBinding {
    /// 流程上下文（event/task 叶表字段 + 引擎注入键 + 上游输出别名）中的点路径
    Context { path: String },
    /// 上游节点输出（`node` = 图内节点 id；`path` 缺省 = 整个输出）
    Output {
        node: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// 常量（类型由生成契约约束）
    Literal { value: Value },
}

/// 目标行绑定（`targetRefs[]`）：实体类型 + 行 id 绑定，独立于普通输入字段。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetRefBinding {
    /// 目标实体（叶表/实体名；发布期校验 NS 归属与基数）
    pub entity: String,
    /// 行 id 绑定（缺省且 `required=false` 时表示本次无目标行）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    /// 必填（缺省 true）
    #[serde(default)]
    pub required: Option<bool>,
}

/// 解析后的目标行引用（id 恒为 string——ID 精度）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedTargetRef {
    pub entity: String,
    pub id: Option<String>,
}

/// 本次执行确认（MUST 来自用户确认通道；图 JSON/LLM/节点配置不得伪造）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OperationConfirmationGrant {
    #[default]
    None,
    Confirmed {
        user_id: i64,
    },
}

impl OperationConfirmationGrant {
    pub fn is_confirmed(&self) -> bool {
        matches!(self, Self::Confirmed { .. })
    }

    pub fn user_id(&self) -> Option<i64> {
        match self {
            Self::Confirmed { user_id } => Some(*user_id),
            Self::None => None,
        }
    }
}

/// 当前安全策略（与发布快照取**更严格者**：任一要求确认即要求确认）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OperationSecurityPolicy {
    pub require_confirmation: bool,
}

impl OperationSecurityPolicy {
    /// 从**当前活发布图**读取安全策略（每次执行实时读取——发布后收紧立即生效，
    /// MUST NOT 使用发布时授权缓存）。
    ///
    /// 读取面：`operationSnapshot.securityPolicy.requireConfirmation`（发布冻结值）
    /// 与图顶层 `securityPolicy.requireConfirmation`（运营期收紧），取**或**。
    pub fn from_graph(graph: &Value) -> Self {
        let read = |value: Option<&Value>| -> bool {
            value
                .and_then(|policy| policy.get("requireConfirmation"))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let frozen = graph
            .get(crate::operation_contract::OPERATION_SNAPSHOT_KEY)
            .and_then(|snapshot| snapshot.get("securityPolicy"));
        let live = graph.get("securityPolicy");
        Self {
            require_confirmation: read(frozen) || read(live),
        }
    }

    /// 与宿主**按请求实时**判定的策略取或（更严格者胜）——发布后收紧立即生效。
    pub fn with_host(self, host: &OperationHostPolicy) -> Self {
        Self {
            require_confirmation: self.require_confirmation || host.require_confirmation,
        }
    }
}

/// 宿主按请求实时判定的执行策略（NGAC/安全开关；MUST NOT 取发布时缓存）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OperationHostPolicy {
    pub require_confirmation: bool,
}

/// 宿主策略来源（进程级开关）：`APPROVAL_OPERATION_REQUIRE_CONFIRMATION=1`
/// 时所有契约操作强制走确认门（运营期收紧通道）。
pub fn host_operation_policy() -> OperationHostPolicy {
    OperationHostPolicy {
        require_confirmation: std::env::var("APPROVAL_OPERATION_REQUIRE_CONFIRMATION")
            .map(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
            .unwrap_or(false),
    }
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// 绑定容器解析：存在但非 object → 拒绝（MUST NOT 静默当空表）。
pub fn binding_container<'a>(
    node: &'a Value,
    key: &str,
) -> Result<Option<&'a Map<String, Value>>, OperationDispatchError> {
    let Some(raw) = node.get(key) else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    raw.as_object().map(Some).ok_or_else(|| {
        OperationDispatchError::new(
            "OPERATION_BINDINGS_MALFORMED",
            None,
            format!(
                "节点 '{key}' MUST 为 object（绑定容器），实际为 {}",
                json_kind(raw)
            ),
        )
    })
}

/// 输出别名的**路径作用域键**（`<图内节点 id>.<别名>`）。
///
/// 兄弟分支共享同一表达式上下文——前缀化保证兄弟节点看不到彼此的输出别名，
/// 只有显式 `from=output` 绑定（按节点 id + 路径）才能跨节点取用。
pub fn scoped_alias_key(graph_node_id: &str, alias: &str) -> String {
    format!("{graph_node_id}.{alias}")
}

/// 续推所需的原始执行上下文（run 相持久化于节点载体 timeline）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OperationResumeContext {
    /// 原实体桥（叶表名, 行 id——字符串保持 ID 精度）
    pub entity: Option<(String, String)>,
    /// 源审批实例（P2-5：续推还原 fk_previous 链）
    pub prev_instance: Option<String>,
    /// 原发起人（P2-4：续推不得把发起人替换为当前操作人）
    pub initiator: Option<String>,
    /// 原实例上下文摘要（P2-4）
    pub comments: Option<String>,
    /// 链内上游输出（图内节点 id → 输出）
    pub upstream: Map<String, Value>,
}

/// 已持久化的用户确认（`timeline.operationConfirmation`）——续推的唯一合法确认来源。
///
/// 只接受由确认路由写入的记录（含确认人与时间），MUST NOT 由图 JSON / LLM / 节点配置生成。
pub fn stored_confirmation(timeline: Option<&Value>) -> Option<i64> {
    let record = timeline?.get("operationConfirmation")?;
    if record.is_null() {
        return None;
    }
    record
        .get("by")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<i64>().ok())
}

/// 从节点载体 timeline 还原续推上下文。
pub fn resume_context_from_timeline(
    timeline: Option<&Value>,
) -> Result<OperationResumeContext, OperationDispatchError> {
    let Some(context) = timeline.and_then(|value| value.get("operationContext")) else {
        return Ok(OperationResumeContext::default());
    };
    if context.is_null() {
        return Ok(OperationResumeContext::default());
    }
    let entity = match (
        context.get("entityTable").and_then(Value::as_str),
        context.get("entityId").and_then(Value::as_str),
    ) {
        (Some(table), Some(id)) => Some((table.to_string(), id.to_string())),
        _ => None,
    };
    let upstream = match context.get("upstream") {
        Some(Value::Object(map)) => map.clone(),
        Some(Value::Null) | None => Map::new(),
        Some(other) => {
            return Err(OperationDispatchError::new(
                "OPERATION_RESUME_CONTEXT_MALFORMED",
                None,
                format!(
                    "operationContext.upstream MUST 为 object，实际为 {}",
                    json_kind(other)
                ),
            ))
        }
    };
    Ok(OperationResumeContext {
        entity,
        prev_instance: context
            .get("prevInstance")
            .and_then(Value::as_str)
            .map(str::to_string),
        initiator: context
            .get("initiator")
            .and_then(Value::as_str)
            .map(str::to_string),
        comments: context
            .get("comments")
            .and_then(Value::as_str)
            .map(str::to_string),
        upstream,
    })
}

/// 确认-only 请求对已挂起节点的处置判据（P1 round5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmationStageDecision {
    /// 事件型挂起 + 需确认 + 公开 confirm=true：记录确认阶段迁移并**保持挂起**
    /// （MUST NOT 完成/推进；MUST NOT 要求客户端提供事件）
    StageAndRemainPending,
    /// 事件型挂起但策略不要求确认：确认-only 请求无意义，拒绝（事件只能由事件续推）
    RejectConfirmationOnly,
    /// 非本场景：走常规续推判据
    Proceed,
}

/// 确认-only 请求的处置判据（单一实现，供续推入口消费）。
pub fn confirmation_staging_decision(
    pending: Option<&PendingOperation>,
    requires_confirmation: bool,
    confirmation: OperationConfirmationGrant,
    event: Option<&str>,
) -> ConfirmationStageDecision {
    if pending.and_then(PendingOperation::defer_reason) != Some(OperationDeferReason::EventDriven)
        || !confirmation.is_confirmed()
        || event.is_some()
    {
        return ConfirmationStageDecision::Proceed;
    }
    if requires_confirmation {
        ConfirmationStageDecision::StageAndRemainPending
    } else {
        ConfirmationStageDecision::RejectConfirmationOnly
    }
}

/// 续推策略门：冻结快照 + 活图 + 宿主实时策略**取更严格者**，需确认即要求本次确认。
pub fn gate_resume(
    contract: &OperationContract,
    policy: &OperationSecurityPolicy,
    grant: OperationConfirmationGrant,
) -> Result<(), OperationDispatchError> {
    if confirmation_required(contract, policy) && !grant.is_confirmed() {
        return Err(OperationDispatchError::new(
            "OPERATION_CONFIRMATION_REQUIRED",
            Some(contract.id()),
            "策略收紧：需经用户确认通道取得本次执行确认",
        ));
    }
    Ok(())
}

/// 事件型操作的续推完成：以**校验过的领域事件载荷**作为操作输出。
///
/// 事件键 MUST 等于契约声明的执行体键（= 事件频道），拒绝任意客户端字符串；
/// 载荷按契约输出必填校验后投影为下游别名。
pub fn complete_event_operation(
    contract: &OperationContract,
    node: &Value,
    event_key: &str,
    payload: &Value,
) -> Result<OperationDispatchOutcome, OperationDispatchError> {
    let declared = contract
        .handler
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| {
            OperationDispatchError::new(
                "OPERATION_EVENT_UNDECLARED",
                Some(contract.id()),
                "事件型操作未声明事件频道（handler 键）——无法校验事件来源",
            )
        })?;
    if declared != event_key.trim() {
        return Err(OperationDispatchError::new(
            "OPERATION_EVENT_MISMATCH",
            Some(contract.id()),
            format!("事件 '{event_key}' 不是操作 '{declared}' 声明的领域事件"),
        ));
    }
    crate::operation_contract::validate_required_payload(payload, &contract.outputs, "output")
        .map_err(|message| {
            OperationDispatchError::new(
                "OPERATION_OUTPUT_INVALID",
                Some(contract.id()),
                format!("事件载荷不满足输出契约：{message}"),
            )
        })?;
    let bindings = apply_output_bindings(payload, binding_container(node, "outputBindings")?)?;
    Ok(OperationDispatchOutcome::Completed {
        output: payload.clone(),
        bindings,
        targets: Vec::new(),
        path_params: Map::new(),
    })
}

// ============================================================
// 链内输出累积 / 挂起续推
// ============================================================

/// 链内输出累积（图内节点 id → 操作输出）。
///
/// `from=output` 绑定按图内节点 id 取上游输出；advance 两条执行路径共用本函数。
pub fn accumulate_chain_output(
    outputs: &mut Map<String, Value>,
    graph_node_id: &str,
    output: &Value,
) {
    if graph_node_id.trim().is_empty() {
        return;
    }
    outputs.insert(graph_node_id.to_string(), output.clone());
}

/// 节点挂起状态（`timeline.operationPending`）解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOperation {
    /// 挂起原因码（`OPERATION_CONFIRMATION_REQUIRED` / `OPERATION_EVENT_DRIVEN`）
    pub reason: String,
    pub detail: Option<String>,
}

impl PendingOperation {
    pub fn defer_reason(&self) -> Option<OperationDeferReason> {
        match self.reason.as_str() {
            r if r == OperationDeferReason::ConfirmationRequired.code() => {
                Some(OperationDeferReason::ConfirmationRequired)
            }
            r if r == OperationDeferReason::EventDriven.code() => {
                Some(OperationDeferReason::EventDriven)
            }
            _ => None,
        }
    }
}

/// 从节点载体 timeline 解析挂起状态（缺失/非法 → None / Err）。
pub fn pending_from_timeline(
    timeline: Option<&Value>,
) -> Result<Option<PendingOperation>, OperationDispatchError> {
    let Some(pending) = timeline.and_then(|value| value.get("operationPending")) else {
        return Ok(None);
    };
    if pending.is_null() {
        return Ok(None);
    }
    let reason = pending
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            OperationDispatchError::new(
                "OPERATION_PENDING_MALFORMED",
                None,
                "operationPending 缺 reason——挂起状态非法",
            )
        })?;
    Ok(Some(PendingOperation {
        reason: reason.to_string(),
        detail: pending
            .get("detail")
            .and_then(Value::as_str)
            .map(str::to_string),
    }))
}

/// 续推判据（确认型/事件型各自的合法入口）。
///
/// - 无挂起状态 → `OPERATION_NOT_PENDING`（不得重复推进已完成节点）；
/// - 确认型：MUST 持本次执行确认（`Confirmed`）；
/// - 事件型：MUST 由领域事件触发（`event` 非空）——通知/LLM/图 JSON 不可伪造；
/// - 未知原因 → `OPERATION_PENDING_UNKNOWN_REASON`（fail-loud）。
pub fn resume_decision(
    pending: Option<&PendingOperation>,
    grant: OperationConfirmationGrant,
    event: Option<&str>,
) -> Result<OperationDeferReason, OperationDispatchError> {
    let pending = pending.ok_or_else(|| {
        OperationDispatchError::new(
            "OPERATION_NOT_PENDING",
            None,
            "节点无挂起状态——不得续推已完成或从未挂起的操作",
        )
    })?;
    match pending.defer_reason() {
        Some(OperationDeferReason::ConfirmationRequired) => {
            if grant.is_confirmed() {
                Ok(OperationDeferReason::ConfirmationRequired)
            } else {
                Err(OperationDispatchError::new(
                    "OPERATION_CONFIRMATION_REQUIRED",
                    None,
                    "需确认操作 MUST 经用户确认通道取得本次执行确认",
                ))
            }
        }
        Some(OperationDeferReason::EventDriven) => {
            if event.map(str::trim).is_some_and(|value| !value.is_empty()) {
                Ok(OperationDeferReason::EventDriven)
            } else {
                Err(OperationDispatchError::new(
                    "OPERATION_EVENT_MISMATCH",
                    None,
                    "事件型操作 MUST 由领域事件续推（缺事件标识）",
                ))
            }
        }
        None => Err(OperationDispatchError::new(
            "OPERATION_PENDING_UNKNOWN_REASON",
            None,
            format!("未知挂起原因 '{}'——fail-loud", pending.reason),
        )),
    }
}

// ============================================================
// 错误 / 结果
// ============================================================

/// 分发错误（`code` = 稳定审计码）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationDispatchError {
    pub code: &'static str,
    pub operation_ref: Option<String>,
    pub message: String,
}

impl OperationDispatchError {
    pub fn new(
        code: &'static str,
        operation_ref: Option<&str>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code,
            operation_ref: operation_ref.map(str::to_string),
            message: message.into(),
        }
    }

    /// 错误分支审计 metadata（流程/节点/原因显式在案）。
    pub fn audit_metadata(&self, flow_id: i64, node_id: i64) -> Value {
        let mut metadata = Map::new();
        metadata.insert("flow_id".into(), serde_json::json!(flow_id.to_string()));
        metadata.insert("node_id".into(), serde_json::json!(node_id.to_string()));
        metadata.insert("reason".into(), serde_json::json!(self.code));
        metadata.insert("code".into(), serde_json::json!(self.code));
        metadata.insert("detail".into(), serde_json::json!(self.message));
        if let Some(reference) = &self.operation_ref {
            metadata.insert("operationRef".into(), serde_json::json!(reference));
        }
        Value::Object(metadata)
    }
}

impl std::fmt::Display for OperationDispatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.operation_ref {
            Some(reference) => write!(f, "[{}] {}：{}", self.code, reference, self.message),
            None => write!(f, "[{}] {}", self.code, self.message),
        }
    }
}

impl std::error::Error for OperationDispatchError {}

impl From<OperationExecutionError> for OperationDispatchError {
    fn from(error: OperationExecutionError) -> Self {
        Self::new(error.code(), None, error.to_string())
    }
}

/// 挂起原因（MUST NOT 推进后继）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationDeferReason {
    /// 需确认：等待经用户确认通道取得的本次执行确认
    ConfirmationRequired,
    /// 事件型操作：等待领域事件回灌（run/resume）
    EventDriven,
}

impl OperationDeferReason {
    pub fn code(&self) -> &'static str {
        match self {
            Self::ConfirmationRequired => "OPERATION_CONFIRMATION_REQUIRED",
            Self::EventDriven => "OPERATION_EVENT_DRIVEN",
        }
    }
}

/// 分发结果。
#[derive(Debug, Clone, PartialEq)]
pub enum OperationDispatchOutcome {
    /// 同步完成：输出已按契约校验，`bindings` = 输出别名投影（供下游条件/绑定）
    Completed {
        output: Value,
        bindings: Map<String, Value>,
        targets: Vec<ResolvedTargetRef>,
        path_params: Map<String, Value>,
    },
    /// 挂起：需确认或事件驱动，调用方 MUST NOT 推进后继
    Deferred {
        reason: OperationDeferReason,
        detail: String,
    },
}

// ============================================================
// 契约解析（快照优先）
// ============================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationContractSource {
    /// 已发布图快照内的不可变契约
    PublishedSnapshot,
    /// 当前 NS 装载的生成契约（快照缺失时的 legacy 回落）
    LiveCatalog,
}

/// 解析结果（快照来源时 `contract` 借用快照，零复制）。
#[derive(Debug)]
pub struct ResolvedOperation<'a> {
    pub operation_ref: String,
    pub schema_version: String,
    pub generated_schema_ref: String,
    pub contract: Cow<'a, OperationContract>,
    pub source: OperationContractSource,
}

/// 节点配置里的操作引用（空串/缺失 → None）。
pub fn node_operation_ref(node: &Value) -> Option<&str> {
    node.get(OPERATION_REF_KEY)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 图内按图级节点 id 定位节点（设计图 `nodes[].id`）。
pub fn find_graph_node<'a>(graph: &'a Value, graph_node_id: &str) -> Option<&'a Value> {
    graph
        .get("nodes")
        .and_then(|v| v.as_array())
        .and_then(|nodes| {
            nodes
                .iter()
                .find(|node| node.get("id").and_then(|v| v.as_str()) == Some(graph_node_id))
        })
}

/// 解析操作契约：**已发布快照优先**，快照存在但缺该操作 ⇒ fail-closed
/// （MUST NOT 回落当前契约——否则已发布版本会随定义漂移）。
pub fn resolve_operation_contract<'a>(
    operation_ref: &str,
    snapshot: Option<&'a OperationSnapshot>,
    catalog: Option<&'a OperationCatalog>,
) -> Result<ResolvedOperation<'a>, OperationDispatchError> {
    if let Some(snapshot) = snapshot {
        let entry = snapshot.resolve(operation_ref).ok_or_else(|| {
            OperationDispatchError::new(
                "OPERATION_NOT_IN_SNAPSHOT",
                Some(operation_ref),
                format!("发布快照不含操作 '{operation_ref}'——已发布版本 MUST 按快照执行，禁止回落当前契约"),
            )
        })?;
        return Ok(ResolvedOperation {
            operation_ref: entry.operation_ref.clone(),
            schema_version: entry.schema_version.clone(),
            generated_schema_ref: entry.generated_schema_ref.clone(),
            contract: Cow::Borrowed(&entry.contract),
            source: OperationContractSource::PublishedSnapshot,
        });
    }
    let Some(catalog) = catalog else {
        return Err(OperationDispatchError::new(
            "OPERATION_CATALOG_UNAVAILABLE",
            Some(operation_ref),
            format!("操作 '{operation_ref}' 无法解析：当前 NS 未装载操作契约"),
        ));
    };
    let contract = catalog.resolve(operation_ref).ok_or_else(|| {
        OperationDispatchError::new(
            "UNKNOWN_OPERATION",
            Some(operation_ref),
            format!("未知操作引用: {operation_ref}"),
        )
    })?;
    Ok(ResolvedOperation {
        operation_ref: contract.id().to_string(),
        schema_version: contract.schema_version().to_string(),
        generated_schema_ref: contract.generated_schema_ref(),
        contract: Cow::Borrowed(contract),
        source: OperationContractSource::LiveCatalog,
    })
}

// ============================================================
// 绑定解析
// ============================================================

fn resolve_path(root: &Value, path: &str) -> Option<Value> {
    let mut current = root;
    if path.trim().is_empty() {
        return Some(current.clone());
    }
    for segment in path.split('.') {
        current = match current {
            Value::Object(map) => map.get(segment)?,
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current.clone())
}

fn parse_binding(value: &Value, field: &str) -> Result<InputBinding, OperationDispatchError> {
    serde_json::from_value::<InputBinding>(value.clone()).map_err(|error| {
        OperationDispatchError::new(
            "OPERATION_BINDING_INVALID",
            None,
            format!("绑定 '{field}' 结构非法：{error}"),
        )
    })
}

fn resolve_binding(
    binding: &InputBinding,
    field: &str,
    context: &Map<String, Value>,
    upstream: &Map<String, Value>,
) -> Result<Value, OperationDispatchError> {
    match binding {
        InputBinding::Context { path } => resolve_path(&Value::Object(context.clone()), path)
            .ok_or_else(|| {
                OperationDispatchError::new(
                    "OPERATION_BINDING_PATH_MISSING",
                    None,
                    format!("绑定 '{field}' 的上下文路径 '{path}' 不可解析"),
                )
            }),
        InputBinding::Output { node, path } => {
            let output = upstream.get(node).ok_or_else(|| {
                OperationDispatchError::new(
                    "OPERATION_BINDING_UPSTREAM_MISSING",
                    None,
                    format!("绑定 '{field}' 的上游节点 '{node}' 无可用输出"),
                )
            })?;
            match path {
                Some(path) => resolve_path(output, path).ok_or_else(|| {
                    OperationDispatchError::new(
                        "OPERATION_BINDING_PATH_MISSING",
                        None,
                        format!("绑定 '{field}' 的上游输出路径 '{node}.{path}' 不可解析"),
                    )
                }),
                None => Ok(output.clone()),
            }
        }
        InputBinding::Literal { value } => Ok(value.clone()),
    }
}

/// 解析 `inputBindings`：每个绑定 MUST 可解析（缺失路径 fail-closed，不落 null）。
pub fn resolve_input_bindings(
    bindings: Option<&Map<String, Value>>,
    context: &Map<String, Value>,
    upstream: &Map<String, Value>,
) -> Result<Map<String, Value>, OperationDispatchError> {
    let mut input = Map::new();
    let Some(bindings) = bindings else {
        return Ok(input);
    };
    for (field, raw) in bindings {
        let binding = parse_binding(raw, field)?;
        let resolved = resolve_binding(&binding, field, context, upstream)?;
        input.insert(field.clone(), resolved);
    }
    Ok(input)
}

/// 解析 `targetRefs`（独立于普通输入；id 恒 string）。
pub fn resolve_target_refs(
    target_refs: Option<&[Value]>,
    context: &Map<String, Value>,
    upstream: &Map<String, Value>,
) -> Result<Vec<ResolvedTargetRef>, OperationDispatchError> {
    let Some(target_refs) = target_refs else {
        return Ok(Vec::new());
    };
    let mut resolved = Vec::with_capacity(target_refs.len());
    for (idx, raw) in target_refs.iter().enumerate() {
        let binding: TargetRefBinding = serde_json::from_value(raw.clone()).map_err(|error| {
            OperationDispatchError::new(
                "OPERATION_TARGET_BINDING_INVALID",
                None,
                format!("targetRefs[{idx}] 结构非法：{error}"),
            )
        })?;
        let required = binding.required.unwrap_or(true);
        let id = match binding.id.as_ref() {
            Some(raw_id) => {
                let id_binding = parse_binding(raw_id, &format!("targetRefs[{idx}].id"))?;
                let value = resolve_binding(
                    &id_binding,
                    &format!("targetRefs[{idx}].id"),
                    context,
                    upstream,
                )?;
                match value {
                    Value::String(id) => Some(id),
                    Value::Null => None,
                    other => {
                        return Err(OperationDispatchError::new(
                            "OPERATION_ID_NOT_STRING",
                            None,
                            format!(
                                "targetRefs[{idx}].id MUST 为字符串（ID 精度），实际为 {}",
                                other
                            ),
                        ))
                    }
                }
            }
            None => None,
        };
        if required && id.is_none() {
            return Err(OperationDispatchError::new(
                "OPERATION_TARGET_MISSING",
                None,
                format!(
                    "targetRefs[{idx}]（entity='{}'）为必填但未解析到目标行 id",
                    binding.entity
                ),
            ));
        }
        resolved.push(ResolvedTargetRef {
            entity: binding.entity,
            id,
        });
    }
    Ok(resolved)
}

/// 解析 Service 路径参数绑定（独立于普通输入字段）。
pub fn resolve_path_params(
    path_bindings: Option<&Map<String, Value>>,
    context: &Map<String, Value>,
    upstream: &Map<String, Value>,
) -> Result<Map<String, Value>, OperationDispatchError> {
    let mut params = Map::new();
    let Some(bindings) = path_bindings else {
        return Ok(params);
    };
    for (name, raw) in bindings {
        let binding = parse_binding(raw, name)?;
        params.insert(
            name.clone(),
            resolve_binding(&binding, name, context, upstream)?,
        );
    }
    Ok(params)
}

/// 输出投影：`outputBindings[<输出字段>] = 下游别名`。
///
/// 绑定字段在输出中缺失/为 null ⇒ 失败（MUST NOT 静默伪造空结果）。
pub fn apply_output_bindings(
    output: &Value,
    output_bindings: Option<&Map<String, Value>>,
) -> Result<Map<String, Value>, OperationDispatchError> {
    let mut bindings = Map::new();
    let Some(output_bindings) = output_bindings else {
        return Ok(bindings);
    };
    for (field, alias) in output_bindings {
        let alias = alias
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                OperationDispatchError::new(
                    "OPERATION_OUTPUT_BINDING_INVALID",
                    None,
                    format!("输出绑定 '{field}' 的别名 MUST 为非空字符串"),
                )
            })?;
        let value = output.get(field).cloned().ok_or_else(|| {
            OperationDispatchError::new(
                "OPERATION_OUTPUT_MISSING",
                None,
                format!("操作输出缺绑定字段 '{field}'——MUST NOT 用空值推进"),
            )
        })?;
        if value.is_null() {
            return Err(OperationDispatchError::new(
                "OPERATION_OUTPUT_MISSING",
                None,
                format!("操作输出字段 '{field}' 为 null——MUST NOT 用空值推进"),
            ));
        }
        bindings.insert(alias.to_string(), value);
    }
    Ok(bindings)
}

// ============================================================
// 分发
// ============================================================

/// 单次分发的输入面（由引擎装配）。
pub struct OperationDispatchRequest<'a> {
    /// 图节点配置（`type=operation`）
    pub node: &'a Value,
    /// 流程上下文（event/task 字段 + 引擎注入键）
    pub context: &'a Map<String, Value>,
    /// 上游节点输出（图内节点 id → 输出）
    pub upstream: &'a Map<String, Value>,
    /// 本次执行确认（自动节点恒为 `None`）
    pub grant: OperationConfirmationGrant,
    /// 当前安全策略（发布后收紧立即生效，不读发布时授权缓存）
    pub policy: &'a OperationSecurityPolicy,
}

/// 确认要求：契约声明与当前策略取**更严格者**。
pub fn confirmation_required(
    contract: &OperationContract,
    policy: &OperationSecurityPolicy,
) -> bool {
    policy.require_confirmation || contract.confirmation == OperationConfirmation::Explicit
}

/// 分发单个 operation 节点。
///
/// 返回 `Ok(Completed)` = 已按契约校验的输出与投影；`Ok(Deferred)` = 需确认/事件
/// 挂起；`Err` = 失败（调用方 MUST 写错误分支审计并安全停驻，MUST NOT 推进）。
pub async fn dispatch_operation_node(
    request: OperationDispatchRequest<'_>,
    snapshot: Option<&OperationSnapshot>,
    catalog: Option<&OperationCatalog>,
    registry: &OperationExecutionRegistry,
    exec: &OperationExecutionContext,
) -> Result<OperationDispatchOutcome, OperationDispatchError> {
    let node = request.node;
    let node_type = node
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if node_type != OPERATION_NODE_TYPE {
        return Err(OperationDispatchError::new(
            "OPERATION_NODE_TYPE_INVALID",
            None,
            format!(
                "节点类型 '{node_type}' 不可分发——契约驱动节点 MUST 为 '{OPERATION_NODE_TYPE}'"
            ),
        ));
    }
    let operation_ref = node_operation_ref(node).ok_or_else(|| {
        OperationDispatchError::new(
            "OPERATION_REF_MISSING",
            None,
            "operation 节点缺 operationRef",
        )
    })?;
    let resolved = resolve_operation_contract(operation_ref, snapshot, catalog)?;
    let contract = resolved.contract.as_ref();

    // 1. 确认门（图 JSON / LLM / 节点配置不可伪造确认）
    if confirmation_required(contract, request.policy) && !request.grant.is_confirmed() {
        return Ok(OperationDispatchOutcome::Deferred {
            reason: OperationDeferReason::ConfirmationRequired,
            detail: format!(
                "操作 '{operation_ref}'（schemaRef={}）需本次执行确认；自动节点不得绕过确认门",
                resolved.generated_schema_ref
            ),
        });
    }

    // 2. 事件型操作：不调用执行体，按领域事件挂起
    if contract.is_event_driven() {
        return Ok(OperationDispatchOutcome::Deferred {
            reason: OperationDeferReason::EventDriven,
            detail: format!(
                "操作 '{operation_ref}' 为事件型执行（execution=event），等待领域事件回灌"
            ),
        });
    }

    // 3. 绑定解析（输入 / 目标行 / 路径参数——互相独立；容器非 object 即拒绝）
    let input_bindings = binding_container(node, "inputBindings")?;
    let input = resolve_input_bindings(input_bindings, request.context, request.upstream)?;
    let target_refs = match node.get("targetRefs") {
        None => None,
        Some(Value::Null) => None,
        Some(Value::Array(items)) => Some(items.as_slice()),
        Some(other) => {
            return Err(OperationDispatchError::new(
                "OPERATION_BINDINGS_MALFORMED",
                Some(operation_ref),
                format!(
                    "节点 'targetRefs' MUST 为 array，实际为 {}",
                    json_kind(other)
                ),
            ))
        }
    };
    let targets = resolve_target_refs(target_refs, request.context, request.upstream)?;
    let path_bindings = binding_container(node, "pathBindings")?;
    let path_params = resolve_path_params(path_bindings, request.context, request.upstream)?;

    // 4. 执行（只经注册执行体；上下文携带认证主体与写径）
    let mut exec = exec.clone();
    exec.targets = targets.clone();
    exec.path_params = path_params.clone();
    let output = registry
        .execute_with_context(&exec, contract, &Value::Object(input))
        .await
        .map_err(|error| {
            OperationDispatchError::new(error.code(), Some(operation_ref), error.to_string())
        })?;

    // 5. 输出投影（缺失即失败）
    let bindings = apply_output_bindings(&output, binding_container(node, "outputBindings")?)?;

    Ok(OperationDispatchOutcome::Completed {
        output,
        bindings,
        targets,
        path_params,
    })
}

/// 输出快照条目的指纹（供引擎在写回/审计面附带，验证输出未漂移）。
pub fn output_fingerprint(output: &Value) -> String {
    content_fingerprint(output)
}

/// 契约必填输入校验（发布期与运行期共用同一判据的薄封装）。
pub fn validate_input(contract: &OperationContract, input: &Value) -> Result<(), String> {
    validate_required_payload(input, &contract.inputs, "input")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation_contract::{OperationCatalog, OperationSnapshot};
    use std::sync::{Arc, Mutex};

    fn contract_json(
        execution: &str,
        confirmation: &str,
        outputs: &[&str],
        version: Option<&str>,
    ) -> Value {
        serde_json::json!({
            "name": {
                "raw": "submit-order",
                "snake": "submit_order",
                "camel": "submitOrder",
                "pascal": "SubmitOrder",
                "kebab": "submit-order"
            },
            "inputs": [{
                "name": {"raw": "orderId", "snake": "order_id", "camel": "orderId", "pascal": "OrderId"},
                "field_type": {"Reference": "Order"},
                "nullable": false
            }],
            "outputs": outputs
                .iter()
                .map(|name| serde_json::json!({
                    "name": {"raw": name, "snake": name, "camel": name, "pascal": name},
                    "field_type": {"String": null},
                    "nullable": false
                }))
                .collect::<Vec<_>>(),
            "service": "orders-service",
            "endpoint": "/operations/submit-order",
            "handler": "submit_order",
            "execution": execution,
            "confirmation": confirmation,
            "schemaVersion": version,
        })
    }

    fn contract(execution: &str, confirmation: &str, outputs: &[&str]) -> OperationContract {
        serde_json::from_value(contract_json(execution, confirmation, outputs, None))
            .expect("contract fixture")
    }

    fn make_catalog(contracts: Vec<OperationContract>) -> OperationCatalog {
        OperationCatalog::from_contracts(contracts).expect("catalog")
    }

    fn published(graph_node: Value, catalog: &OperationCatalog) -> Value {
        crate::operation_contract::snapshot_graph(
            &serde_json::json!({ "nodes": [graph_node] }),
            Some(catalog),
        )
    }

    fn node(bindings: Value) -> Value {
        serde_json::json!({
            "id": "n1",
            "type": OPERATION_NODE_TYPE,
            "operationRef": "submit-order",
            "inputBindings": bindings,
            "outputBindings": {"orderNo": "orderNoAlias"},
            "targetRefs": [{
                "entity": "sales-order",
                "id": {"from": "context", "path": "order.id"}
            }],
            "pathBindings": {"orderId": {"from": "context", "path": "order.id"}}
        })
    }

    /// 执行体调用记录：(user_id, flow_id, input, targets)
    type RecordedCall = (Option<i64>, Option<i64>, Value, Vec<ResolvedTargetRef>);

    /// 记录调用上下文与输入的执行体。
    struct RecordingHandler {
        calls: Arc<Mutex<Vec<RecordedCall>>>,
        output: Value,
    }

    #[async_trait::async_trait]
    impl crate::operation_contract::OperationHandler for RecordingHandler {
        async fn execute(
            &self,
            _contract: &OperationContract,
            _input: &Value,
        ) -> Result<Value, String> {
            Ok(self.output.clone())
        }

        async fn execute_with_context(
            &self,
            ctx: &crate::operation_contract::OperationExecutionContext,
            _contract: &OperationContract,
            input: &Value,
        ) -> Result<Value, String> {
            self.calls.lock().unwrap().push((
                ctx.user_id,
                ctx.flow_id,
                input.clone(),
                ctx.targets.clone(),
            ));
            Ok(self.output.clone())
        }
    }

    struct FailingHandler;

    #[async_trait::async_trait]
    impl crate::operation_contract::OperationHandler for FailingHandler {
        async fn execute(&self, _: &OperationContract, _: &Value) -> Result<Value, String> {
            Err("domain write rejected".into())
        }
    }

    struct EmptyOutputHandler;

    #[async_trait::async_trait]
    impl crate::operation_contract::OperationHandler for EmptyOutputHandler {
        async fn execute(&self, _: &OperationContract, _: &Value) -> Result<Value, String> {
            Ok(serde_json::json!({}))
        }
    }

    fn context() -> Map<String, Value> {
        let mut ctx = Map::new();
        ctx.insert(
            "order".into(),
            serde_json::json!({ "id": "9007199254740993" }),
        );
        ctx
    }

    fn exec_ctx() -> crate::operation_contract::OperationExecutionContext {
        crate::operation_contract::OperationExecutionContext {
            user_id: Some(7),
            flow_id: Some(3),
            node_id: Some(9),
            request: crate::operation_contract::OperationRequestMeta {
                trace_id: Some("trace-1".into()),
                channel: Some("flow-advance".into()),
            },
            ..Default::default()
        }
    }

    fn registry(
        handler: Arc<dyn crate::operation_contract::OperationHandler>,
    ) -> OperationExecutionRegistry {
        let registry = OperationExecutionRegistry::default();
        registry.register("submit_order", handler);
        registry
    }

    fn request<'a>(
        node: &'a Value,
        ctx: &'a Map<String, Value>,
        upstream: &'a Map<String, Value>,
        grant: OperationConfirmationGrant,
        policy: &'a OperationSecurityPolicy,
    ) -> OperationDispatchRequest<'a> {
        OperationDispatchRequest {
            node,
            context: ctx,
            upstream,
            grant,
            policy,
        }
    }

    #[tokio::test]
    async fn sync_success_projects_output_and_resolves_bindings() {
        let contract = contract("service", "none", &["orderNo"]);
        let catalog = make_catalog(vec![contract]);
        let graph = published(
            node(serde_json::json!({
                "orderId": {"from": "context", "path": "order.id"}
            })),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let registry = registry(Arc::new(RecordingHandler {
            calls: calls.clone(),
            output: serde_json::json!({ "orderNo": "SO-1" }),
        }));
        let empty = Map::new();
        let policy = OperationSecurityPolicy::default();
        let graph_node = find_graph_node(&graph, "n1").unwrap();
        let outcome = dispatch_operation_node(
            request(
                graph_node,
                &context(),
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect("dispatch");

        let OperationDispatchOutcome::Completed {
            output,
            bindings,
            targets,
            path_params,
        } = outcome
        else {
            panic!("expected Completed");
        };
        assert_eq!(output, serde_json::json!({ "orderNo": "SO-1" }));
        assert_eq!(bindings["orderNoAlias"], "SO-1");
        // 目标行独立解析且 id 保持字符串（>2^53 逐位不变）
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].id.as_deref(), Some("9007199254740993"));
        assert_eq!(path_params["orderId"], "9007199254740993");
        // 执行体拿到上下文（认证主体 / 流程 / 目标行）与已绑定输入
        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, Some(7));
        assert_eq!(recorded[0].1, Some(3));
        assert_eq!(recorded[0].2["orderId"], "9007199254740993");
        assert_eq!(recorded[0].3[0].entity, "sales-order");
    }

    #[tokio::test]
    async fn event_driven_operation_defers_without_invoking_handler() {
        let contract = contract("event", "none", &[]);
        let catalog = make_catalog(vec![contract]);
        let graph = published(
            serde_json::json!({
                "id": "n1",
                "type": OPERATION_NODE_TYPE,
                "operationRef": "submit-order"
            }),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let registry = registry(Arc::new(RecordingHandler {
            calls: calls.clone(),
            output: serde_json::json!({}),
        }));
        let empty = Map::new();
        let policy = OperationSecurityPolicy::default();
        let outcome = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &empty,
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect("dispatch");
        assert!(matches!(
            outcome,
            OperationDispatchOutcome::Deferred {
                reason: OperationDeferReason::EventDriven,
                ..
            }
        ));
        assert!(
            calls.lock().unwrap().is_empty(),
            "事件型操作 MUST NOT 调执行体"
        );
    }

    #[tokio::test]
    async fn unknown_handler_fails_closed_with_audit_facts() {
        let catalog = make_catalog(vec![contract("service", "none", &[])]);
        let graph = published(
            node(serde_json::json!({"orderId": {"from": "context", "path": "order.id"}})),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let registry = OperationExecutionRegistry::default();
        let empty = Map::new();
        let policy = OperationSecurityPolicy::default();
        let error = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &context(),
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect_err("未注册执行体 MUST 失败");
        assert_eq!(error.code, "OPERATION_HANDLER_NOT_REGISTERED");
        let metadata = error.audit_metadata(3, 9);
        assert_eq!(metadata["flow_id"], "3");
        assert_eq!(metadata["node_id"], "9");
        assert_eq!(metadata["reason"], "OPERATION_HANDLER_NOT_REGISTERED");
        assert_eq!(metadata["operationRef"], "submit-order");
    }

    #[tokio::test]
    async fn missing_required_output_is_not_fabricated() {
        let catalog = make_catalog(vec![contract("service", "none", &["orderNo"])]);
        let graph = published(
            node(serde_json::json!({"orderId": {"from": "context", "path": "order.id"}})),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let registry = registry(Arc::new(EmptyOutputHandler));
        let empty = Map::new();
        let policy = OperationSecurityPolicy::default();
        let error = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &context(),
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect_err("缺必填输出 MUST 失败");
        assert_eq!(error.code, "OPERATION_OUTPUT_INVALID");
    }

    #[tokio::test]
    async fn output_binding_on_missing_field_fails() {
        let mut loose_output = contract("service", "none", &["otherField"]);
        loose_output.outputs[0].nullable = true;
        let catalog = make_catalog(vec![loose_output]);
        let graph = published(
            node(serde_json::json!({"orderId": {"from": "context", "path": "order.id"}})),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let registry = registry(Arc::new(EmptyOutputHandler));
        let empty = Map::new();
        let policy = OperationSecurityPolicy::default();
        let error = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &context(),
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect_err("输出绑定字段缺失 MUST 失败");
        assert_eq!(error.code, "OPERATION_OUTPUT_MISSING");
    }

    #[tokio::test]
    async fn handler_failure_keeps_error_with_audit_code() {
        let catalog = make_catalog(vec![contract("service", "none", &[])]);
        let graph = published(
            node(serde_json::json!({"orderId": {"from": "context", "path": "order.id"}})),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let registry = registry(Arc::new(FailingHandler));
        let empty = Map::new();
        let policy = OperationSecurityPolicy::default();
        let error = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &context(),
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect_err("执行体失败 MUST 失败");
        assert_eq!(error.code, "OPERATION_EXECUTION_FAILED");
        assert!(error.message.contains("domain write rejected"));
    }

    #[tokio::test]
    async fn confirmation_required_blocks_auto_node_and_tightening_applies() {
        let catalog = make_catalog(vec![contract("service", "explicit", &[])]);
        let graph = published(
            serde_json::json!({
                "id": "n1",
                "type": OPERATION_NODE_TYPE,
                "operationRef": "submit-order",
                "inputBindings": {"orderId": {"from": "context", "path": "order.id"}}
            }),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let registry = registry(Arc::new(RecordingHandler {
            calls: calls.clone(),
            output: serde_json::json!({}),
        }));
        let empty = Map::new();
        let ctx_map = context();
        let policy = OperationSecurityPolicy::default();

        // 自动节点（无用户确认）→ 挂起，不执行
        let outcome = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &ctx_map,
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect("dispatch");
        assert!(matches!(
            outcome,
            OperationDispatchOutcome::Deferred {
                reason: OperationDeferReason::ConfirmationRequired,
                ..
            }
        ));
        assert!(calls.lock().unwrap().is_empty());

        // 经用户确认通道取得的本次确认 → 执行
        let outcome = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &ctx_map,
                &empty,
                OperationConfirmationGrant::Confirmed { user_id: 7 },
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect("dispatch");
        assert!(matches!(
            outcome,
            OperationDispatchOutcome::Completed { .. }
        ));
        assert_eq!(calls.lock().unwrap().len(), 1);

        // 发布后策略收紧：契约无确认要求也被更严格策略强制挂起（不读发布时缓存）
        let loose = make_catalog(vec![contract("service", "none", &[])]);
        let graph = published(
            serde_json::json!({
                "id": "n1",
                "type": OPERATION_NODE_TYPE,
                "operationRef": "submit-order",
                "inputBindings": {"orderId": {"from": "context", "path": "order.id"}}
            }),
            &loose,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let tightened = OperationSecurityPolicy {
            require_confirmation: true,
        };
        let outcome = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &ctx_map,
                &empty,
                OperationConfirmationGrant::None,
                &tightened,
            ),
            Some(&snapshot),
            Some(&loose),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect("dispatch");
        assert!(matches!(
            outcome,
            OperationDispatchOutcome::Deferred {
                reason: OperationDeferReason::ConfirmationRequired,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn published_snapshot_v1_wins_over_live_v2_catalog() {
        let v1 = contract("service", "none", &["orderNo"]);
        let v1_catalog = make_catalog(vec![v1]);
        let v2 = serde_json::from_value::<OperationContract>(contract_json(
            "service",
            "none",
            &["orderNo"],
            Some("v2"),
        ))
        .unwrap();
        let v2_catalog = make_catalog(vec![v2]);

        let graph_node = node(serde_json::json!({
            "orderId": {"from": "context", "path": "order.id"}
        }));
        let graph = published(graph_node.clone(), &v1_catalog);
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        assert_eq!(
            snapshot.resolve("submit-order").unwrap().schema_version,
            "v1"
        );

        // 新发布使用 v2（版本化 schemaRef 不覆盖 v1 快照）
        let graph_v2 = published(graph_node, &v2_catalog);
        let snapshot_v2 = OperationSnapshot::from_graph(&graph_v2).unwrap().unwrap();
        assert_eq!(
            snapshot_v2
                .resolve("submit-order")
                .unwrap()
                .generated_schema_ref,
            "submit-order@v2"
        );
        assert_eq!(
            snapshot
                .resolve("submit-order")
                .unwrap()
                .generated_schema_ref,
            "submit-order@v1"
        );

        // v1 已发布实例：即使活 catalog 已是 v2，也仅按 v1 快照解析
        let resolved =
            resolve_operation_contract("submit-order", Some(&snapshot), Some(&v2_catalog))
                .expect("v1 快照可解析");
        assert_eq!(resolved.schema_version, "v1");
        assert_eq!(resolved.source, OperationContractSource::PublishedSnapshot);
        assert_eq!(resolved.contract.schema_version(), "v1");

        // 快照缺该操作 ⇒ fail-closed（不得回落活 catalog）
        let empty_snapshot = OperationSnapshot::default();
        let error =
            resolve_operation_contract("submit-order", Some(&empty_snapshot), Some(&v2_catalog))
                .expect_err("快照缺操作 MUST 失败");
        assert_eq!(error.code, "OPERATION_NOT_IN_SNAPSHOT");

        // 回滚（重发 v1 批）仍解析同一契约内容与执行体键
        let rolled_back =
            resolve_operation_contract("submit-order", Some(&snapshot), Some(&v2_catalog))
                .expect("rollback resolve");
        assert_eq!(
            rolled_back.contract.fingerprint(),
            v1_catalog.resolve("submit-order").unwrap().fingerprint()
        );
        assert_eq!(
            rolled_back.contract.handler.as_deref(),
            Some("submit_order")
        );
    }

    #[tokio::test]
    async fn missing_input_and_bad_binding_path_fail_closed() {
        let catalog = make_catalog(vec![contract("service", "none", &[])]);
        let graph = published(
            serde_json::json!({
                "id": "n1",
                "type": OPERATION_NODE_TYPE,
                "operationRef": "submit-order"
            }),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let registry = registry(Arc::new(EmptyOutputHandler));
        let empty = Map::new();
        let policy = OperationSecurityPolicy::default();

        // 必填输入未绑定
        let error = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &context(),
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect_err("缺必填输入 MUST 失败");
        assert_eq!(error.code, "OPERATION_INPUT_INVALID");

        // 绑定路径不可解析 → 失败（不落 null）
        let graph = published(
            node(serde_json::json!({
                "orderId": {"from": "context", "path": "order.missing"}
            })),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let error = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &context(),
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect_err("绑定路径缺失 MUST 失败");
        assert_eq!(error.code, "OPERATION_BINDING_PATH_MISSING");
    }

    #[tokio::test]
    async fn non_operation_node_type_is_rejected() {
        let catalog = make_catalog(vec![contract("service", "none", &[])]);
        let registry = registry(Arc::new(EmptyOutputHandler));
        let empty = Map::new();
        let policy = OperationSecurityPolicy::default();
        let action_node = serde_json::json!({
            "id": "n1",
            "type": "approval",
            "operationRef": "submit-order"
        });
        let error = dispatch_operation_node(
            request(
                &action_node,
                &empty,
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            None,
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect_err("非 operation 节点 MUST 拒绝");
        assert_eq!(error.code, "OPERATION_NODE_TYPE_INVALID");
    }

    #[tokio::test]
    async fn upstream_output_binding_resolves_from_previous_node() {
        let catalog = make_catalog(vec![contract("service", "none", &["orderNo"])]);
        let graph = published(
            serde_json::json!({
                "id": "n1",
                "type": OPERATION_NODE_TYPE,
                "operationRef": "submit-order",
                "inputBindings": {"orderId": {"from": "output", "node": "n0", "path": "id"}},
                "outputBindings": {"orderNo": "orderNoAlias"}
            }),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let registry = registry(Arc::new(RecordingHandler {
            calls: calls.clone(),
            output: serde_json::json!({ "orderNo": "SO-2" }),
        }));
        let mut upstream = Map::new();
        upstream.insert("n0".into(), serde_json::json!({ "id": "SO-1" }));
        let policy = OperationSecurityPolicy::default();
        let empty = Map::new();
        let outcome = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &empty,
                &upstream,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect("dispatch");
        assert!(matches!(
            outcome,
            OperationDispatchOutcome::Completed { .. }
        ));
        assert_eq!(calls.lock().unwrap()[0].2["orderId"], "SO-1");
    }

    #[test]
    fn production_registry_installs_builtin_handler() {
        let _ = crate::operation_contract::install_production_registry();
        let registry =
            crate::operation_contract::execution_registry().expect("production registry installed");
        assert!(registry.contains(crate::operation_contract::BUILTIN_AUDIT_HANDLER));
        assert!(!registry.is_empty(), "生产注册表 MUST NOT 为空");
    }

    #[tokio::test]
    async fn production_path_reaches_builtin_handler() {
        let _ = crate::operation_contract::install_production_registry();
        let registry = crate::operation_contract::execution_registry().expect("registry");
        let mut builtin = contract("service", "none", &[]);
        builtin.handler = Some(crate::operation_contract::BUILTIN_AUDIT_HANDLER.to_string());
        let catalog = make_catalog(vec![builtin]);
        let graph = published(
            serde_json::json!({
                "id": "n1",
                "type": OPERATION_NODE_TYPE,
                "operationRef": "submit-order",
                "inputBindings": {"orderId": {"from": "context", "path": "order.id"}}
            }),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let empty = Map::new();
        let ctx_map = context();
        let policy = OperationSecurityPolicy::default();
        let error = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &ctx_map,
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            registry.as_ref(),
            &exec_ctx(),
        )
        .await
        .expect_err("无 DB 上下文的内置执行体 MUST 显式失败");
        // 错误来自执行体自身（可达证明），而非 OPERATION_HANDLER_NOT_REGISTERED
        assert_eq!(error.code, "OPERATION_EXECUTION_FAILED");
        assert!(error.message.contains("DB 连接"), "{}", error.message);
    }

    #[tokio::test]
    async fn consecutive_operation_nodes_share_upstream_outputs() {
        let catalog = make_catalog(vec![contract("service", "none", &["orderNo"])]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let registry = registry(Arc::new(RecordingHandler {
            calls: calls.clone(),
            output: serde_json::json!({ "orderNo": "SO-1" }),
        }));
        let empty = Map::new();
        let policy = OperationSecurityPolicy::default();

        // 节点 A：带输出绑定（输入来自流程上下文）
        let graph_a = published(
            serde_json::json!({
                "id": "n1",
                "type": OPERATION_NODE_TYPE,
                "operationRef": "submit-order",
                "inputBindings": {"orderId": {"from": "context", "path": "order.id"}},
                "outputBindings": {"orderNo": "orderNoAlias"}
            }),
            &catalog,
        );
        let snapshot_a = OperationSnapshot::from_graph(&graph_a).unwrap().unwrap();
        let first = dispatch_operation_node(
            request(
                find_graph_node(&graph_a, "n1").unwrap(),
                &context(),
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot_a),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect("A dispatch");
        let OperationDispatchOutcome::Completed {
            output, bindings, ..
        } = first
        else {
            panic!("A completed");
        };
        assert_eq!(bindings["orderNoAlias"], "SO-1");
        let mut outputs = Map::new();
        accumulate_chain_output(&mut outputs, "n1", &output);

        // 节点 B：必填输入来自 A 的输出（from=output）
        let graph_b = published(
            serde_json::json!({
                "id": "n2",
                "type": OPERATION_NODE_TYPE,
                "operationRef": "submit-order",
                "inputBindings": {"orderId": {"from": "output", "node": "n1", "path": "orderNo"}},
                "outputBindings": {"orderNo": "nextOrderNo"}
            }),
            &catalog,
        );
        let snapshot_b = OperationSnapshot::from_graph(&graph_b).unwrap().unwrap();
        let context = Map::new();
        let second = dispatch_operation_node(
            request(
                find_graph_node(&graph_b, "n2").unwrap(),
                &context,
                &outputs,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot_b),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect("B dispatch");
        assert!(matches!(second, OperationDispatchOutcome::Completed { .. }));
        assert_eq!(calls.lock().unwrap()[1].2["orderId"], "SO-1");
        // 上游缺失即 fail-closed（不留空值）
        let error = dispatch_operation_node(
            request(
                find_graph_node(&graph_b, "n2").unwrap(),
                &context,
                &Map::new(),
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot_b),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect_err("缺上游输出 MUST 失败");
        assert_eq!(error.code, "OPERATION_BINDING_UPSTREAM_MISSING");
    }

    #[tokio::test]
    async fn restore_preserves_historical_snapshot_and_executes_v1() {
        let v1 = contract("service", "none", &["orderNo"]);
        let v1_catalog = make_catalog(vec![v1]);
        let mut v2_json = contract_json("service", "none", &["orderNo"], Some("v2"));
        v2_json["inputs"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "name": {"raw": "tenantId", "snake": "tenant_id", "camel": "tenantId", "pascal": "TenantId"},
                "field_type": {"String": null},
                "nullable": false
            }));
        let v2: OperationContract = serde_json::from_value(v2_json).unwrap();
        let v2_catalog = make_catalog(vec![v2]);

        let graph_node = serde_json::json!({
            "id": "n1",
            "type": OPERATION_NODE_TYPE,
            "operationRef": "submit-order",
            "inputBindings": {"orderId": {"from": "context", "path": "order.id"}},
            "outputBindings": {"orderNo": "orderNoAlias"}
        });
        let published_v1 = published(graph_node, &v1_catalog);

        // 恢复 = 以历史发布图重发新批次，而当前 catalog 已是 v2
        let restored =
            crate::operation_contract::restore_snapshot_graph(&published_v1, Some(&v2_catalog))
                .expect("restore");
        let snapshot = OperationSnapshot::from_graph(&restored).unwrap().unwrap();
        let entry = snapshot.resolve("submit-order").unwrap();
        assert_eq!(entry.schema_version, "v1", "回滚 MUST 保留历史快照");
        assert_eq!(
            entry.contract.inputs.len(),
            1,
            "历史契约内容不得被当前契约覆盖"
        );

        // 执行恢复后的操作：仅 v1 契约（只需 orderId）可通过
        let calls = Arc::new(Mutex::new(Vec::new()));
        let registry = registry(Arc::new(RecordingHandler {
            calls: calls.clone(),
            output: serde_json::json!({ "orderNo": "SO-R" }),
        }));
        let policy = OperationSecurityPolicy::default();
        let outcome = dispatch_operation_node(
            request(
                find_graph_node(&restored, "n1").unwrap(),
                &context(),
                &Map::new(),
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&v2_catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect("恢复后 MUST 按 v1 契约执行成功");
        assert!(matches!(
            outcome,
            OperationDispatchOutcome::Completed { .. }
        ));
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn live_graph_policy_tightens_execution_through_production_registry() {
        let _ = crate::operation_contract::install_production_registry();
        let installed = crate::operation_contract::execution_registry().expect("registry");
        let catalog = make_catalog(vec![contract("service", "none", &[])]);
        let mut graph = published(
            serde_json::json!({
                "id": "n1",
                "type": OPERATION_NODE_TYPE,
                "operationRef": "submit-order",
                "inputBindings": {"orderId": {"from": "context", "path": "order.id"}}
            }),
            &catalog,
        );
        // 发布后运营期收紧（活图），且契约本身无确认要求
        graph["securityPolicy"] = serde_json::json!({ "requireConfirmation": true });
        let policy = OperationSecurityPolicy::from_graph(&graph);
        assert!(policy.require_confirmation);
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let empty = Map::new();
        let ctx = context();

        let deferred = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &ctx,
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            installed.as_ref(),
            &exec_ctx(),
        )
        .await
        .expect("dispatch");
        assert!(matches!(
            deferred,
            OperationDispatchOutcome::Deferred {
                reason: OperationDeferReason::ConfirmationRequired,
                ..
            }
        ));
        // 确认后照常进入执行台（内置注册表无该执行体 → 未注册 fail-closed）
        let after_confirm = dispatch_operation_node(
            request(
                find_graph_node(&graph, "n1").unwrap(),
                &ctx,
                &empty,
                OperationConfirmationGrant::Confirmed { user_id: 7 },
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            installed.as_ref(),
            &exec_ctx(),
        )
        .await
        .expect_err("确认后应进入执行面");
        assert_eq!(after_confirm.code, "OPERATION_HANDLER_NOT_REGISTERED");
    }

    #[test]
    fn resume_decision_covers_confirmation_event_and_invalid_states() {
        let pending = |reason: &str| PendingOperation {
            reason: reason.to_string(),
            detail: None,
        };
        let confirmation = pending(OperationDeferReason::ConfirmationRequired.code());
        assert_eq!(
            resume_decision(Some(&confirmation), OperationConfirmationGrant::None, None)
                .unwrap_err()
                .code,
            "OPERATION_CONFIRMATION_REQUIRED"
        );
        assert_eq!(
            resume_decision(
                Some(&confirmation),
                OperationConfirmationGrant::Confirmed { user_id: 7 },
                None
            )
            .unwrap(),
            OperationDeferReason::ConfirmationRequired
        );

        let event = pending(OperationDeferReason::EventDriven.code());
        assert_eq!(
            resume_decision(Some(&event), OperationConfirmationGrant::None, None)
                .unwrap_err()
                .code,
            "OPERATION_EVENT_MISMATCH"
        );
        assert_eq!(
            resume_decision(
                Some(&event),
                OperationConfirmationGrant::None,
                Some("PaymentSettled")
            )
            .unwrap(),
            OperationDeferReason::EventDriven
        );

        assert_eq!(
            resume_decision(
                None,
                OperationConfirmationGrant::Confirmed { user_id: 1 },
                None
            )
            .unwrap_err()
            .code,
            "OPERATION_NOT_PENDING"
        );
        assert_eq!(
            resume_decision(
                Some(&pending("OPERATION_UNKNOWN")),
                OperationConfirmationGrant::Confirmed { user_id: 1 },
                Some("X")
            )
            .unwrap_err()
            .code,
            "OPERATION_PENDING_UNKNOWN_REASON"
        );

        let parsed = pending_from_timeline(Some(&serde_json::json!({
            "operationPending": {
                "reason": "OPERATION_CONFIRMATION_REQUIRED",
                "detail": "需确认"
            }
        })))
        .unwrap()
        .unwrap();
        assert_eq!(parsed.reason, "OPERATION_CONFIRMATION_REQUIRED");
        assert_eq!(parsed.detail.as_deref(), Some("需确认"));
        assert!(pending_from_timeline(Some(&serde_json::json!({
            "operationPending": { "detail": "缺 reason" }
        })))
        .is_err());
        assert_eq!(pending_from_timeline(None).unwrap(), None);
    }

    #[test]
    fn normal_publish_rebuilds_and_restore_fails_loud_on_bad_snapshot() {
        let v1 = contract("service", "none", &["orderNo"]);
        let v1_catalog = make_catalog(vec![v1]);
        let v2: OperationContract =
            serde_json::from_value(contract_json("service", "none", &["orderNo"], Some("v2")))
                .unwrap();
        let v2_catalog = make_catalog(vec![v2]);
        let graph_node = serde_json::json!({
            "id": "n1",
            "type": OPERATION_NODE_TYPE,
            "operationRef": "submit-order",
            "inputBindings": {"orderId": {"from": "context", "path": "order.id"}}
        });
        let published_v1 = published(graph_node, &v1_catalog);
        // 正常发布（Rebuild）不信任图内既有快照 → 用当前契约重建为 v2
        let republished =
            crate::operation_contract::snapshot_graph(&published_v1, Some(&v2_catalog));
        let rebuilt = OperationSnapshot::from_graph(&republished)
            .unwrap()
            .unwrap();
        assert_eq!(
            rebuilt.resolve("submit-order").unwrap().schema_version,
            "v2"
        );
        // 恢复路径遇到非法/更高版本快照 → fail-loud（不得静默当缺失重建）
        let mut broken = published_v1.clone();
        broken[crate::operation_contract::OPERATION_SNAPSHOT_KEY] =
            serde_json::json!({ "v": 99, "contracts": {} });
        assert!(
            crate::operation_contract::restore_snapshot_graph(&broken, Some(&v2_catalog)).is_err()
        );
        let mut malformed = published_v1.clone();
        malformed[crate::operation_contract::OPERATION_SNAPSHOT_KEY] =
            serde_json::json!({ "v": 1, "contracts": "oops" });
        assert!(
            crate::operation_contract::restore_snapshot_graph(&malformed, Some(&v2_catalog))
                .is_err()
        );
    }

    #[test]
    fn host_policy_or_frozen_and_event_completion_provenance() {
        let frozen = OperationSecurityPolicy::from_graph(&serde_json::json!({
            crate::operation_contract::OPERATION_SNAPSHOT_KEY: {
                "v": 1,
                "contracts": {},
                "securityPolicy": { "requireConfirmation": true }
            }
        }));
        assert!(frozen.require_confirmation);
        let host = OperationHostPolicy {
            require_confirmation: true,
        };
        assert!(
            OperationSecurityPolicy::default()
                .with_host(&host)
                .require_confirmation
        );
        assert!(
            !OperationSecurityPolicy::default()
                .with_host(&OperationHostPolicy::default())
                .require_confirmation
        );

        let event_contract = contract("event", "none", &["orderNo"]);
        let node = serde_json::json!({
            "id": "n1",
            "type": OPERATION_NODE_TYPE,
            "operationRef": "submit-order",
            "outputBindings": {"orderNo": "orderNoAlias"}
        });
        // 未声明事件频道 → fail-loud；事件键不符 → fail-loud（任意客户端字符串不可作来源）
        let mut undeclared = event_contract.clone();
        undeclared.handler = None;
        assert_eq!(
            complete_event_operation(&undeclared, &node, "PaymentSettled", &serde_json::json!({}))
                .unwrap_err()
                .code,
            "OPERATION_EVENT_UNDECLARED"
        );
        assert_eq!(
            complete_event_operation(
                &event_contract,
                &node,
                "ArbitraryClientString",
                &serde_json::json!({ "orderNo": "SO-1" })
            )
            .unwrap_err()
            .code,
            "OPERATION_EVENT_MISMATCH"
        );
        // 事件载荷按输出契约校验后完成（事件型续推真正的完成路径）
        let outcome = complete_event_operation(
            &event_contract,
            &node,
            "submit_order",
            &serde_json::json!({ "orderNo": "SO-1" }),
        )
        .expect("event completion");
        let OperationDispatchOutcome::Completed {
            bindings, output, ..
        } = outcome
        else {
            panic!("event completion must complete");
        };
        assert_eq!(output["orderNo"], "SO-1");
        assert_eq!(bindings["orderNoAlias"], "SO-1");
        assert_eq!(
            complete_event_operation(
                &event_contract,
                &node,
                "submit_order",
                &serde_json::json!({})
            )
            .unwrap_err()
            .code,
            "OPERATION_OUTPUT_INVALID"
        );
    }

    #[test]
    fn scoped_alias_and_resume_context_round_trip() {
        assert_eq!(scoped_alias_key("n1", "orderNo"), "n1.orderNo");
        let timeline = serde_json::json!({
            "operationContext": {
                "entityTable": "zc_id_task",
                "entityId": "9007199254740993",
                "upstream": { "n1": { "orderNo": "SO-1" } }
            }
        });
        let ctx = resume_context_from_timeline(Some(&timeline)).expect("context");
        assert_eq!(
            ctx.entity,
            Some(("zc_id_task".to_string(), "9007199254740993".to_string()))
        );
        assert_eq!(ctx.upstream["n1"]["orderNo"], "SO-1");
        assert_eq!(
            resume_context_from_timeline(Some(&serde_json::json!({
                "operationContext": { "upstream": 5 }
            })))
            .unwrap_err()
            .code,
            "OPERATION_RESUME_CONTEXT_MALFORMED"
        );
        // 台账/上下文缺失 → 空上下文（不伪造实体）
        assert_eq!(
            resume_context_from_timeline(None).unwrap(),
            OperationResumeContext::default()
        );
    }

    #[test]
    fn malformed_binding_containers_are_rejected() {
        let node = serde_json::json!({ "inputBindings": [1, 2] });
        assert_eq!(
            binding_container(&node, "inputBindings").unwrap_err().code,
            "OPERATION_BINDINGS_MALFORMED"
        );
        let ok = serde_json::json!({ "inputBindings": { "a": 1 } });
        assert!(binding_container(&ok, "inputBindings").unwrap().is_some());
        let absent = serde_json::json!({});
        assert!(binding_container(&absent, "inputBindings")
            .unwrap()
            .is_none());
    }

    #[test]
    fn resume_gate_and_event_retry_cover_tightening() {
        let loose = contract("service", "none", &[]);
        // 宽松契约 + 策略收紧 ⇒ 拒绝
        assert_eq!(
            gate_resume(
                &loose,
                &OperationSecurityPolicy {
                    require_confirmation: true
                },
                OperationConfirmationGrant::None
            )
            .unwrap_err()
            .code,
            "OPERATION_CONFIRMATION_REQUIRED"
        );
        assert!(gate_resume(
            &loose,
            &OperationSecurityPolicy {
                require_confirmation: true
            },
            OperationConfirmationGrant::Confirmed { user_id: 7 }
        )
        .is_ok());
        // 契约本身 explicit ⇒ 无策略收紧也要求确认
        let explicit = contract("service", "explicit", &[]);
        assert!(gate_resume(
            &explicit,
            &OperationSecurityPolicy::default(),
            OperationConfirmationGrant::None
        )
        .is_err());

        // 事件载荷先校验后完成：非法载荷失败 ⇒ 修正后可重试成功（不消耗状态）
        let event_contract = contract("event", "none", &["orderNo"]);
        let node = serde_json::json!({
            "id": "n1",
            "type": OPERATION_NODE_TYPE,
            "operationRef": "submit-order"
        });
        assert_eq!(
            complete_event_operation(
                &event_contract,
                &node,
                "submit_order",
                &serde_json::json!({})
            )
            .unwrap_err()
            .code,
            "OPERATION_OUTPUT_INVALID"
        );
        assert!(complete_event_operation(
            &event_contract,
            &node,
            "submit_order",
            &serde_json::json!({ "orderNo": "SO-1" })
        )
        .is_ok());
    }

    #[test]
    fn resume_seeds_downstream_outputs_from_persisted_chain() {
        // A 已完成（输出入库）→ 恢复上下文带 A 的输出 → C 的 from=output 绑定可解析
        let timeline = serde_json::json!({
            "operationContext": {
                "upstream": { "n1": { "orderNo": "SO-A" } },
                "entityTable": "zc_id_task",
                "entityId": "42"
            }
        });
        let resume = resume_context_from_timeline(Some(&timeline)).expect("resume context");
        let mut outputs = resume.upstream.clone();
        accumulate_chain_output(
            &mut outputs,
            "n2",
            &serde_json::json!({ "orderNo": "SO-B" }),
        );
        let context: Map<String, Value> = Map::new();
        let mut input_bindings = Map::new();
        input_bindings.insert(
            "orderId".to_string(),
            serde_json::json!({"from": "output", "node": "n1", "path": "orderNo"}),
        );
        let resolved = resolve_input_bindings(Some(&input_bindings), &context, &outputs)
            .expect("bind from persisted upstream");
        assert_eq!(resolved["orderId"], "SO-A");
        assert_eq!(outputs["n2"]["orderNo"], "SO-B");
    }

    #[tokio::test]
    async fn explicit_event_operation_completes_after_stored_confirmation() {
        // 显式确认 + 事件型：先挂确认，确认后转事件挂起，事件到达后按持久化确认完成
        let event_contract = contract("event", "explicit", &["orderNo"]);
        let catalog = make_catalog(vec![event_contract.clone()]);
        let graph = published(
            serde_json::json!({
                "id": "n1",
                "type": OPERATION_NODE_TYPE,
                "operationRef": "submit-order",
                "inputBindings": {"orderId": {"from": "context", "path": "order.id"}},
                "outputBindings": {"orderNo": "orderNoAlias"}
            }),
            &catalog,
        );
        let snapshot = OperationSnapshot::from_graph(&graph).unwrap().unwrap();
        let registry = registry(Arc::new(RecordingHandler {
            calls: Arc::new(Mutex::new(Vec::new())),
            output: serde_json::json!({ "orderNo": "SO-E" }),
        }));
        let empty = Map::new();
        let policy = OperationSecurityPolicy::default();
        let node = find_graph_node(&graph, "n1").unwrap();

        let first = dispatch_operation_node(
            request(
                node,
                &context(),
                &empty,
                OperationConfirmationGrant::None,
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect("dispatch");
        assert!(matches!(
            first,
            OperationDispatchOutcome::Deferred {
                reason: OperationDeferReason::ConfirmationRequired,
                ..
            }
        ));
        let second = dispatch_operation_node(
            request(
                node,
                &context(),
                &empty,
                OperationConfirmationGrant::Confirmed { user_id: 7 },
                &policy,
            ),
            Some(&snapshot),
            Some(&catalog),
            &registry,
            &exec_ctx(),
        )
        .await
        .expect("dispatch");
        assert!(
            matches!(
                second,
                OperationDispatchOutcome::Deferred {
                    reason: OperationDeferReason::EventDriven,
                    ..
                }
            ),
            "确认后事件型仍应等待领域事件"
        );

        // 确认已持久化 → 事件续推可消费该确认而非伪造
        let timeline = serde_json::json!({
            "operationConfirmation": { "by": "7", "at": "2026-11-09T00:00:00Z" }
        });
        let stored = stored_confirmation(Some(&timeline)).expect("stored confirmation");
        assert_eq!(stored, 7);
        let stored_grant = OperationConfirmationGrant::Confirmed { user_id: stored };
        assert!(gate_resume(&event_contract, &policy, stored_grant).is_ok());
        assert_eq!(
            gate_resume(&event_contract, &policy, OperationConfirmationGrant::None)
                .unwrap_err()
                .code,
            "OPERATION_CONFIRMATION_REQUIRED"
        );
        let completed = complete_event_operation(
            &event_contract,
            node,
            "submit_order",
            &serde_json::json!({ "orderNo": "SO-E" }),
        )
        .expect("event completion with stored confirmation");
        assert!(matches!(
            completed,
            OperationDispatchOutcome::Completed { .. }
        ));
        assert_eq!(stored_confirmation(None), None);
        assert_eq!(
            stored_confirmation(Some(&serde_json::json!({ "operationConfirmation": {} }))),
            None
        );
    }

    #[test]
    fn resume_context_restores_initiator_and_comments() {
        let timeline = serde_json::json!({
            "operationContext": {
                "entityTable": "zc_id_event",
                "entityId": "7",
                "initiator": "9007199254740993",
                "comments": "发起原因",
                "prevInstance": "41",
                "upstream": {}
            }
        });
        let ctx = resume_context_from_timeline(Some(&timeline)).expect("context");
        assert_eq!(ctx.initiator.as_deref(), Some("9007199254740993"));
        assert_eq!(ctx.comments.as_deref(), Some("发起原因"));
        assert_eq!(ctx.prev_instance.as_deref(), Some("41"));
    }

    #[test]
    fn event_pending_tightening_stages_confirmation_then_event_completes() {
        let event_contract = contract("event", "none", &["orderNo"]);
        let node = serde_json::json!({
            "id": "n1",
            "type": OPERATION_NODE_TYPE,
            "operationRef": "submit-order",
            "outputBindings": {"orderNo": "orderNoAlias"}
        });
        // 已挂起为事件型
        let pending = PendingOperation {
            reason: OperationDeferReason::EventDriven.code().to_string(),
            detail: None,
        };

        // 发布后宿主策略收紧 + 公开 confirm=true（无事件/载荷）
        let tightened = OperationSecurityPolicy::default().with_host(&OperationHostPolicy {
            require_confirmation: true,
        });
        assert!(tightened.require_confirmation);
        assert_eq!(
            confirmation_staging_decision(
                Some(&pending),
                tightened.require_confirmation,
                OperationConfirmationGrant::Confirmed { user_id: 7 },
                None
            ),
            ConfirmationStageDecision::StageAndRemainPending
        );
        // 显式确认契约同样走登记-保持挂起
        let explicit_event = contract("event", "explicit", &["orderNo"]);
        assert!(confirmation_required(
            &explicit_event,
            &OperationSecurityPolicy::default()
        ));
        assert_eq!(
            confirmation_staging_decision(
                Some(&pending),
                confirmation_required(&explicit_event, &OperationSecurityPolicy::default()),
                OperationConfirmationGrant::Confirmed { user_id: 7 },
                None
            ),
            ConfirmationStageDecision::StageAndRemainPending
        );
        // 事件请求/无确认/非事件挂起 → 不进入登记分支
        assert_eq!(
            confirmation_staging_decision(
                Some(&pending),
                true,
                OperationConfirmationGrant::Confirmed { user_id: 7 },
                Some("submit_order")
            ),
            ConfirmationStageDecision::Proceed
        );
        assert_eq!(
            confirmation_staging_decision(
                Some(&pending),
                true,
                OperationConfirmationGrant::None,
                None
            ),
            ConfirmationStageDecision::Proceed
        );
        // 策略不要求确认时确认-only 请求无意义 → 拒绝
        assert_eq!(
            confirmation_staging_decision(
                Some(&pending),
                false,
                OperationConfirmationGrant::Confirmed { user_id: 7 },
                None
            ),
            ConfirmationStageDecision::RejectConfirmationOnly
        );

        // 登记后的持久化确认被内部事件续推消费并完成
        let timeline = serde_json::json!({
            "operationConfirmation": { "by": "7", "at": "2026-11-09T00:00:00Z" }
        });
        let stored = stored_confirmation(Some(&timeline)).expect("stored grant");
        let grant = OperationConfirmationGrant::Confirmed { user_id: stored };
        assert!(gate_resume(&event_contract, &tightened, grant).is_ok());
        // 重复确认：状态幂等（同一记录仍满足判据，不重复完成）
        assert_eq!(stored_confirmation(Some(&timeline)), Some(7));
        let completed = complete_event_operation(
            &event_contract,
            &node,
            "submit_order",
            &serde_json::json!({ "orderNo": "SO-T" }),
        )
        .expect("event completes with stored grant");
        assert!(matches!(
            completed,
            OperationDispatchOutcome::Completed { .. }
        ));
        // 无持久化确认时事件续推仍被门禁拒绝（不放宽）
        assert_eq!(
            gate_resume(
                &event_contract,
                &tightened,
                OperationConfirmationGrant::None
            )
            .unwrap_err()
            .code,
            "OPERATION_CONFIRMATION_REQUIRED"
        );
    }

    #[test]
    fn id_precision_rejects_numeric_target_ids() {
        let mut ctx = Map::new();
        ctx.insert("order".into(), serde_json::json!({ "id": 42 }));
        let error = resolve_target_refs(
            Some(&[serde_json::json!({
                "entity": "sales-order",
                "id": {"from": "context", "path": "order.id"}
            })]),
            &ctx,
            &Map::new(),
        )
        .expect_err("数值 id MUST 拒绝");
        assert_eq!(error.code, "OPERATION_ID_NOT_STRING");
    }
}
