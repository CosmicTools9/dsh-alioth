//! Operation contract runtime resolver.
//!
//! Source = generated `generated/frontend/operations/contracts.json` under each
//! Service in the current namespace. The generated document is an adapter DTO;
//! it is not a second hand-maintained model.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// 契约驱动节点类型（发布白名单 + 运行时执行分支的同一判据）。
///
/// `operationRef` MUST 只出现在本类型节点上：其他节点携带 `operationRef`
/// 会被发布校验拒绝（避免「引用了操作但引擎按旧语义当人工节点执行」的静默降级）。
pub const OPERATION_NODE_TYPE: &str = "operation";

/// 发布图快照内操作快照域键。
pub const OPERATION_SNAPSHOT_KEY: &str = "operationSnapshot";

/// 操作快照结构版本（`operationSnapshot.v`）；解析到更高版本 MUST fail-loud。
pub const OPERATION_SNAPSHOT_VERSION: u32 = 1;

/// 契约缺省生成版本（`contracts.json` 未声明 `schemaVersion` 时）。
pub const DEFAULT_SCHEMA_VERSION: &str = "v1";

/// 内容指纹（sha256 hex，稳定序列化输入）。
pub fn content_fingerprint(value: &serde_json::Value) -> String {
    let canonical = serde_json::to_string(value).unwrap_or_default();
    let digest = Sha256::digest(canonical.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct OperationName {
    #[serde(default)]
    pub raw: String,
    #[serde(default)]
    pub snake: String,
    #[serde(default)]
    pub camel: String,
    #[serde(default)]
    pub pascal: String,
    #[serde(default)]
    pub kebab: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct OperationFieldName {
    #[serde(default)]
    pub raw: String,
    #[serde(default)]
    pub snake: String,
    #[serde(default)]
    pub camel: String,
    #[serde(default)]
    pub pascal: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct OperationFieldContract {
    pub name: OperationFieldName,
    /// Externally tagged `FieldType` JSON; kept as Value so the runtime adapter
    /// does not need to depend on the generation model crate.
    #[serde(default)]
    pub field_type: serde_json::Value,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub nullable: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum OperationExecutionKind {
    #[default]
    Local,
    Service,
    Event,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum OperationConfirmation {
    #[default]
    None,
    Explicit,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OperationContract {
    pub name: OperationName,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub inputs: Vec<OperationFieldContract>,
    #[serde(default)]
    pub outputs: Vec<OperationFieldContract>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub handler: Option<String>,
    #[serde(default)]
    pub execution: OperationExecutionKind,
    #[serde(default)]
    pub confirmation: OperationConfirmation,
    /// 生成契约版本（generatedSchemaRef 的版本段；缺省 = [`DEFAULT_SCHEMA_VERSION`]）。
    #[serde(
        default,
        alias = "schemaVersion",
        skip_serializing_if = "Option::is_none"
    )]
    pub schema_version: Option<String>,
}

impl OperationContract {
    pub fn id(&self) -> &str {
        &self.name.kebab
    }

    /// 生成契约版本（版本化 generatedSchemaRef 的版本段）。
    pub fn schema_version(&self) -> &str {
        self.schema_version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SCHEMA_VERSION)
    }

    /// 版本化生成 schema 引用（前端注册表按此精确取预编译 Zod schema）。
    pub fn generated_schema_ref(&self) -> String {
        format!("{}@{}", self.id(), self.schema_version())
    }

    /// 契约内容指纹（含版本段；同版本内容变更亦变更指纹）。
    pub fn fingerprint(&self) -> String {
        content_fingerprint(&serde_json::to_value(self).unwrap_or(serde_json::Value::Null))
    }

    /// 输入 schema 内容指纹。
    pub fn input_fingerprint(&self) -> String {
        content_fingerprint(&serde_json::to_value(&self.inputs).unwrap_or(serde_json::Value::Null))
    }

    /// 输出 schema 内容指纹。
    pub fn output_fingerprint(&self) -> String {
        content_fingerprint(&serde_json::to_value(&self.outputs).unwrap_or(serde_json::Value::Null))
    }

    /// 执行类型是否走领域事件（异步，不经注册执行体）。
    pub fn is_event_driven(&self) -> bool {
        self.execution == OperationExecutionKind::Event
    }

    pub fn validate(&self, source: &Path) -> Result<(), String> {
        if self.id().trim().is_empty() {
            return Err(format!("{}: operation id 为空", source.display()));
        }
        if self
            .endpoint
            .as_deref()
            .is_some_and(|endpoint| !endpoint.starts_with('/') || endpoint.contains(' '))
        {
            return Err(format!(
                "{}: operation '{}' endpoint 非法",
                source.display(),
                self.id()
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct OperationCatalog {
    contracts: HashMap<String, OperationContract>,
}

impl OperationCatalog {
    pub fn from_contracts(contracts: Vec<OperationContract>) -> Result<Self, String> {
        let mut out = HashMap::with_capacity(contracts.len());
        for contract in contracts {
            let id = contract.id().to_string();
            if id.trim().is_empty() {
                return Err("operation id 为空".to_string());
            }
            if out.insert(id.clone(), contract).is_some() {
                return Err(format!("operation id 在当前 NS 内重复: {id}"));
            }
        }
        Ok(Self { contracts: out })
    }

    pub fn load_from_ns_base(base: &Path) -> Result<Self, String> {
        let (catalog, errors) = Self::load_from_ns_base_tolerant(base);
        if let Some(error) = errors.into_iter().next() {
            return Err(error);
        }
        Ok(catalog)
    }

    /// 启动期容错加载：跳过坏掉的 Service 契约并返回告警；
    /// 契约缺失/非法由 validate/publish 的绑定校验 fail-closed。
    pub fn load_from_ns_base_tolerant(base: &Path) -> (Self, Vec<String>) {
        let mut contracts = HashMap::new();
        let mut errors = Vec::new();
        for root in [
            base.join("Apps").join("Services"),
            base.join("Sources").join("Apps").join("Services"),
            base.join("Services"),
        ] {
            if !root.is_dir() {
                continue;
            }
            let entries = match std::fs::read_dir(&root) {
                Ok(entries) => entries,
                Err(error) => {
                    errors.push(format!("{}: {error}", root.display()));
                    continue;
                }
            };
            for entry in entries.flatten() {
                if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                let file = entry
                    .path()
                    .join("backend")
                    .join("generated")
                    .join("frontend")
                    .join("operations")
                    .join("contracts.json");
                if !file.is_file() {
                    continue;
                }
                let raw = match std::fs::read_to_string(&file) {
                    Ok(raw) => raw,
                    Err(error) => {
                        errors.push(format!("{}: {error}", file.display()));
                        continue;
                    }
                };
                let parsed: Vec<OperationContract> = match serde_json::from_str(&raw) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        errors.push(format!("{}: {error}", file.display()));
                        continue;
                    }
                };
                for contract in parsed {
                    if let Err(error) = contract.validate(&file) {
                        errors.push(error);
                        continue;
                    }
                    let id = contract.id().to_string();
                    match contracts.entry(id) {
                        std::collections::hash_map::Entry::Occupied(entry) => {
                            errors.push(format!("operation id 在当前 NS 内重复: {}", entry.key()));
                        }
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            entry.insert(contract);
                        }
                    }
                }
            }
        }
        (Self { contracts }, errors)
    }

    pub fn resolve(&self, operation_ref: &str) -> Option<&OperationContract> {
        self.contracts.get(operation_ref)
    }

    pub fn list(&self) -> Vec<&OperationContract> {
        let mut out: Vec<_> = self.contracts.values().collect();
        out.sort_by(|a, b| a.id().cmp(b.id()));
        out
    }
}

pub trait OperationResolver: Send + Sync {
    fn resolve(&self, operation_ref: &str) -> Option<&OperationContract>;
    fn list(&self) -> Vec<&OperationContract>;
}

/// 执行请求元数据（审计/授权/追踪用；由宿主装配，图 JSON 不可提供）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationRequestMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// 触发通道（http / scheduler / event / designer-preview）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

/// 执行上下文：组合根注册的真实 NS 执行体依此认证（当前用户/NGAC）并写库
/// （`pool`），并据流程/节点定位审计面。设计期预览不携带 `pool`。
#[derive(Clone, Default)]
pub struct OperationExecutionContext {
    pub pool: Option<sqlx::PgPool>,
    pub namespace: Option<String>,
    /// 本次执行的操作人（当前 NGAC 主体）
    pub user_id: Option<i64>,
    pub flow_id: Option<i64>,
    pub node_id: Option<i64>,
    pub request: OperationRequestMeta,
    /// 本次调用的目标行绑定（由分发层解析后填入，独立于普通输入字段）
    pub targets: Vec<crate::operation_dispatch::ResolvedTargetRef>,
    /// 本次调用的 Service 路径参数（由分发层解析后填入）
    pub path_params: serde_json::Map<String, serde_json::Value>,
}

impl OperationExecutionContext {
    pub fn new(pool: sqlx::PgPool, user_id: i64) -> Self {
        Self {
            pool: Some(pool),
            user_id: Some(user_id),
            ..Default::default()
        }
    }

    pub fn has_db(&self) -> bool {
        self.pool.is_some()
    }
}

/// 注册执行体错误（typed：分发层据此产出审计码）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationExecutionError {
    /// 契约未声明执行体键
    HandlerMissing(String),
    /// 执行体键未在当前组合根注册
    HandlerNotRegistered(String),
    /// 输入不满足契约必填
    InputInvalid(String),
    /// 输出不满足契约必填（含输出缺失）
    OutputInvalid(String),
    /// 执行体自身失败
    HandlerFailed(String),
}

impl OperationExecutionError {
    /// 审计码（稳定标识，供错误分支审计与前端分类）。
    pub fn code(&self) -> &'static str {
        match self {
            Self::HandlerMissing(_) => "OPERATION_HANDLER_UNDECLARED",
            Self::HandlerNotRegistered(_) => "OPERATION_HANDLER_NOT_REGISTERED",
            Self::InputInvalid(_) => "OPERATION_INPUT_INVALID",
            Self::OutputInvalid(_) => "OPERATION_OUTPUT_INVALID",
            Self::HandlerFailed(_) => "OPERATION_EXECUTION_FAILED",
        }
    }
}

impl std::fmt::Display for OperationExecutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HandlerMissing(msg)
            | Self::HandlerNotRegistered(msg)
            | Self::InputInvalid(msg)
            | Self::OutputInvalid(msg)
            | Self::HandlerFailed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for OperationExecutionError {}

#[async_trait::async_trait]
pub trait OperationHandler: Send + Sync {
    async fn execute(
        &self,
        contract: &OperationContract,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, String>;

    /// 上下文感知执行。默认回落到无上下文 `execute`——既有注册执行体无需改动
    /// 即满足新协议；需要认证/写库的真实 NS 执行体覆写本方法消费 `ctx`。
    async fn execute_with_context(
        &self,
        _ctx: &OperationExecutionContext,
        contract: &OperationContract,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.execute(contract, input).await
    }
}

/// 执行体注册表。
///
/// 句柄表在 `RwLock` 内：宿主安装生产注册表（[`install_production_registry`]）之后，
/// NS 组合根仍可经 [`register_operation_handler`] **追加**本 ns 执行体（安装与追加
/// 是同一份实例，分发层读取同一注册表，无第二份拷贝）。
#[derive(Default)]
pub struct OperationExecutionRegistry {
    handlers: std::sync::RwLock<HashMap<String, Arc<dyn OperationHandler>>>,
}

impl OperationExecutionRegistry {
    /// 注册（同键覆盖）。启动期与运行期追加共用本入口。
    pub fn register(&self, handler_key: impl Into<String>, handler: Arc<dyn OperationHandler>) {
        self.handlers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(handler_key.into(), handler);
    }

    pub fn contains(&self, handler_key: &str) -> bool {
        self.handlers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(handler_key)
    }

    pub fn handler(&self, handler_key: &str) -> Option<Arc<dyn OperationHandler>> {
        self.handlers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(handler_key)
            .cloned()
    }

    pub fn len(&self) -> usize {
        self.handlers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.handlers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }

    /// 兼容入口（既有调用方）：等价于无上下文执行，错误转字符串。
    pub async fn execute(
        &self,
        contract: &OperationContract,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.execute_with_context(&OperationExecutionContext::default(), contract, input)
            .await
            .map_err(|error| error.to_string())
    }

    /// 上下文感知执行（分发层唯一入口）：输入校验 → 执行体解析 → 执行 → 输出校验。
    pub async fn execute_with_context(
        &self,
        ctx: &OperationExecutionContext,
        contract: &OperationContract,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, OperationExecutionError> {
        validate_required_payload(input, &contract.inputs, "input")
            .map_err(OperationExecutionError::InputInvalid)?;
        let handler_key = contract
            .handler
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .ok_or_else(|| {
                OperationExecutionError::HandlerMissing(format!(
                    "operation '{}' 未声明执行体键",
                    contract.id()
                ))
            })?;
        // 句柄先克隆再 await：不跨 await 持有读锁（追加注册不被执行阻塞）。
        let handler = self.handler(handler_key).ok_or_else(|| {
            OperationExecutionError::HandlerNotRegistered(format!(
                "operation '{}' 执行体未注册: {handler_key}",
                contract.id()
            ))
        })?;
        let output = handler
            .execute_with_context(ctx, contract, input)
            .await
            .map_err(OperationExecutionError::HandlerFailed)?;
        validate_required_payload(&output, &contract.outputs, "output")
            .map_err(OperationExecutionError::OutputInvalid)?;
        Ok(output)
    }
}

static EXECUTION_REGISTRY: OnceLock<Arc<OperationExecutionRegistry>> = OnceLock::new();

/// Framework 内置执行体键：写一条审计事实（`action`/`subject` 输入）。
///
/// 生产注册表的**非空**保证：任何未经 NS 注册的操作节点都会以
/// `OPERATION_HANDLER_NOT_REGISTERED` fail-closed，而本键经宿主装配后可达。
pub const BUILTIN_AUDIT_HANDLER: &str = "framework.record-audit";

/// Framework 内置执行体：经执行上下文写审计（需 `pool`；无 DB 上下文即失败）。
pub struct FrameworkAuditHandler;

#[async_trait::async_trait]
impl OperationHandler for FrameworkAuditHandler {
    async fn execute(
        &self,
        contract: &OperationContract,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.execute_with_context(&OperationExecutionContext::default(), contract, input)
            .await
    }

    async fn execute_with_context(
        &self,
        ctx: &OperationExecutionContext,
        contract: &OperationContract,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let pool = ctx.pool.as_ref().ok_or_else(|| {
            format!(
                "{} 需要执行上下文的 DB 连接（宿主未注入 pool）",
                BUILTIN_AUDIT_HANDLER
            )
        })?;
        let action = input
            .get("action")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("operation.execute");
        let subject = input
            .get("subject")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("operation:{}", contract.id()));
        common::audit::record_audit_event_with_metadata(
            pool,
            ctx.user_id.unwrap_or(common::SYSTEM_USER_ID),
            "system:operation-executor",
            &subject,
            action,
            &common::audit::Decision::NotApplicable,
            serde_json::json!({
                "operationRef": contract.id(),
                "flowId": ctx.flow_id.map(|id| id.to_string()),
                "nodeId": ctx.node_id.map(|id| id.to_string()),
                "traceId": ctx.request.trace_id,
            }),
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "recorded": true }))
    }
}

/// 生产执行注册表：Framework 内置执行体（非空基线）。
pub fn production_registry() -> OperationExecutionRegistry {
    let registry = OperationExecutionRegistry::default();
    registry.register(BUILTIN_AUDIT_HANDLER, Arc::new(FrameworkAuditHandler));
    registry
}

/// 安装生产执行注册表（宿主 MUST 在开始服务前调用）。
///
/// `ns_handlers` = NS 组合根注册执行体（键 → 实现）；同键覆盖内置实现。
/// 单次安装语义：重复调用只首个生效。
pub fn install_production_registry_with(
    ns_handlers: Vec<(String, Arc<dyn OperationHandler>)>,
) -> bool {
    let registry = production_registry();
    for (key, handler) in ns_handlers {
        registry.register(key, handler);
    }
    install_execution_registry(registry)
}

/// 安装生产执行注册表（无 NS 追加执行体时的最简入口——仍含内置执行体）。
pub fn install_production_registry() -> bool {
    install_production_registry_with(Vec::new())
}

/// 安装进程级执行注册表（单次安装语义：重复调用只首个生效，不覆盖）。
///
/// 组合根（Gateway host / NS 服务）在启动期装配本 NS 的执行体后安装；分发层
/// 经 [`execution_registry`] 消费同一份注册表。未安装 = 空表 ⇒ 任何操作节点
/// 执行都以 `OPERATION_HANDLER_NOT_REGISTERED` fail-closed（不伪造成功）。
pub fn install_execution_registry(registry: OperationExecutionRegistry) -> bool {
    EXECUTION_REGISTRY.set(Arc::new(registry)).is_ok()
}

/// 进程级执行注册表句柄（未安装 → None）。
pub fn execution_registry() -> Option<Arc<OperationExecutionRegistry>> {
    EXECUTION_REGISTRY.get().cloned()
}

/// 向**已安装**的进程级注册表追加一个执行体（NS 组合根启动期钩子消费）。
///
/// 组合根时序：宿主先 [`install_production_registry`]（内置执行体非空基线），
/// 之后 NS 在自有启动期钩子里按契约 `handler` 键追加本 ns 执行体——追加进的是
/// **同一份**已安装注册表（追加不是第二次安装，不重置内置执行体）。
///
/// 幂等：同键重复注册 = 覆盖（actix App 工厂按 worker 各调用一次钩子，重复追加安全）。
/// 未安装注册表 ⇒ `Err`（fail-closed：契约为「宿主 MUST 先安装」，静默丢弃会让
/// 所有操作节点退化为 `OPERATION_HANDLER_NOT_REGISTERED` 且无处定位）。
pub fn register_operation_handler(
    handler_key: impl Into<String>,
    handler: Arc<dyn OperationHandler>,
) -> Result<(), String> {
    let registry = execution_registry().ok_or_else(|| {
        "operation execution registry 尚未安装（宿主 MUST 先调用 install_production_registry）"
            .to_string()
    })?;
    let key = handler_key.into();
    registry.register(key.clone(), handler);
    debug_assert!(registry.contains(&key));
    Ok(())
}

pub(crate) fn validate_required_payload(
    payload: &serde_json::Value,
    fields: &[OperationFieldContract],
    side: &str,
) -> Result<(), String> {
    let object = payload
        .as_object()
        .ok_or_else(|| format!("operation {side} 必须是 JSON object"))?;
    for field in fields.iter().filter(|field| !field.nullable) {
        if object
            .get(&field.name.camel)
            .is_none_or(serde_json::Value::is_null)
        {
            return Err(format!(
                "operation {side} 缺必填字段 '{}'",
                field.name.camel
            ));
        }
    }
    Ok(())
}

impl OperationResolver for OperationCatalog {
    fn resolve(&self, operation_ref: &str) -> Option<&OperationContract> {
        OperationCatalog::resolve(self, operation_ref)
    }

    fn list(&self) -> Vec<&OperationContract> {
        OperationCatalog::list(self)
    }
}

/// 保存前 validate 与 publish 共用的操作绑定校验（输入顺序稳定、错误可定位）。
///
/// 节点类型与 `operationRef` 的一致性也在本判据内（fail-closed）：
/// — `operationRef` 出现在非 `operation` 节点 → 拒绝（引擎会按旧语义静默执行）；
/// — `operation` 节点缺 `operationRef` → 拒绝（无契约可执行）。
pub fn validate_operation_bindings(
    nodes: &[serde_json::Value],
    catalog: Option<&OperationCatalog>,
) -> Vec<crate::scan::ScanFinding> {
    let mut findings = Vec::new();
    for (idx, node) in nodes.iter().enumerate() {
        let node_type = node
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let node_ref = node
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| Some(idx.to_string()));
        let is_operation_node = node_type == OPERATION_NODE_TYPE;
        let (raw_reference, operation_ref) = match node.get("operationRef") {
            None => (None, None),
            Some(serde_json::Value::String(raw)) => {
                let trimmed = raw.trim();
                (Some(raw.clone()), Some(trimmed).filter(|s| !s.is_empty()))
            }
            Some(other) => (Some(other.to_string()), None),
        };
        // P2-6：键存在但非字符串 / 空串 ⇒ 非法（不因节点类型分流被静默忽略）
        let ref_invalid = matches!(
            node.get("operationRef"),
            Some(serde_json::Value::String(raw)) if raw.trim().is_empty()
        ) || matches!(
            node.get("operationRef"),
            Some(value) if !value.is_string()
        );
        if ref_invalid {
            findings.push(crate::scan::ScanFinding::error(
                "OPERATION_REF_INVALID",
                node_ref.clone(),
                format!(
                    "operationRef 非法（MUST 为非空字符串，实际 {:?}）——无论节点类型一律拒绝",
                    raw_reference
                ),
            ));
            if !is_operation_node {
                continue;
            }
        }
        // P2-8：绑定容器/targetRefs 形态与运行期同判据（发布期即拒）
        for key in ["inputBindings", "outputBindings", "pathBindings"] {
            if let Some(value) = node.get(key) {
                if !value.is_null() && !value.is_object() {
                    findings.push(crate::scan::ScanFinding::error(
                        "OPERATION_BINDINGS_MALFORMED",
                        node_ref.clone(),
                        format!("节点 '{key}' MUST 为 object（绑定容器）"),
                    ));
                }
            }
        }
        if let Some(value) = node.get("targetRefs") {
            if !value.is_null() && !value.is_array() {
                findings.push(crate::scan::ScanFinding::error(
                    "OPERATION_BINDINGS_MALFORMED",
                    node_ref.clone(),
                    "节点 'targetRefs' MUST 为 array".to_string(),
                ));
            }
        }
        if ref_invalid {
            continue;
        }
        let operation_ref: &str = match (is_operation_node, operation_ref) {
            (false, Some(reference)) => {
                findings.push(crate::scan::ScanFinding::error(
                    "OPERATION_REF_ON_NON_OPERATION_NODE",
                    node_ref,
                    format!(
                        "节点类型 '{node_type}' 不得携带 operationRef '{reference}'——契约驱动节点 MUST 为 '{OPERATION_NODE_TYPE}' 类型（fail-closed，禁止静默按旧语义执行）"
                    ),
                ));
                continue;
            }
            (true, None) => {
                findings.push(crate::scan::ScanFinding::error(
                    "OPERATION_REF_MISSING",
                    node_ref,
                    format!("'{OPERATION_NODE_TYPE}' 节点缺 operationRef——契约驱动节点 MUST 显式引用操作"),
                ));
                continue;
            }
            (false, None) => continue,
            (true, Some(reference)) => reference,
        };
        let Some(catalog) = catalog else {
            findings.push(crate::scan::ScanFinding::error(
                "OPERATION_CATALOG_UNAVAILABLE",
                node_ref,
                format!("operation '{operation_ref}' 无法校验：当前 NS 未装载操作契约"),
            ));
            continue;
        };
        let Some(contract) = catalog.resolve(operation_ref) else {
            findings.push(crate::scan::ScanFinding::error(
                "UNKNOWN_OPERATION",
                node_ref,
                format!("未知操作引用: {operation_ref}"),
            ));
            continue;
        };
        if contract.handler.as_deref().unwrap_or("").trim().is_empty() {
            findings.push(crate::scan::ScanFinding::error(
                "OPERATION_EXECUTOR_MISSING",
                node_ref.clone(),
                format!("操作 '{operation_ref}' 未声明执行体键"),
            ));
        }
        let input_bindings = node.get("inputBindings").and_then(|v| v.as_object());
        for field in contract.inputs.iter().filter(|field| !field.nullable) {
            let bound = input_bindings
                .and_then(|bindings| bindings.get(&field.name.camel))
                .is_some_and(|value| !value.is_null());
            if !bound {
                findings.push(crate::scan::ScanFinding::error(
                    "OPERATION_INPUT_UNBOUND",
                    node_ref.clone(),
                    format!(
                        "操作 '{operation_ref}' 的必填输入 '{}' 未绑定",
                        field.name.camel
                    ),
                ));
            }
        }
        if let Some(bindings) = input_bindings {
            let allowed: std::collections::HashSet<&str> = contract
                .inputs
                .iter()
                .map(|field| field.name.camel.as_str())
                .collect();
            for key in bindings.keys() {
                if !allowed.contains(key.as_str()) {
                    findings.push(crate::scan::ScanFinding::error(
                        "OPERATION_INPUT_UNKNOWN",
                        node_ref.clone(),
                        format!("操作 '{operation_ref}' 的输入绑定 '{key}' 不在契约中"),
                    ));
                }
            }
        }
        if let Some(bindings) = node.get("outputBindings").and_then(|v| v.as_object()) {
            let allowed: std::collections::HashSet<&str> = contract
                .outputs
                .iter()
                .map(|field| field.name.camel.as_str())
                .collect();
            for key in bindings.keys() {
                if !allowed.contains(key.as_str()) {
                    findings.push(crate::scan::ScanFinding::error(
                        "OPERATION_OUTPUT_UNKNOWN",
                        node_ref.clone(),
                        format!("操作 '{operation_ref}' 的输出绑定 '{key}' 不在契约中"),
                    ));
                }
            }
        }
    }
    findings
}

/// 发布快照中的单操作条目：解析后的不可变契约 + 版本化 schema 引用 + 内容指纹。
///
/// 已发布/在途实例只读本条目的契约内容，不跟随后续 `contracts.json` 漂移；
/// 回滚（重发旧批）时被引用执行体键与 schema 内容仍在快照内，故仍可执行。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OperationSnapshotEntry {
    /// 操作 id（= 节点 `operationRef`）
    pub operation_ref: String,
    /// 生成契约版本（generatedSchemaRef 版本段）
    pub schema_version: String,
    /// 版本化生成 schema 引用（`<id>@<version>`）
    pub generated_schema_ref: String,
    /// 解析后的不可变契约内容
    pub contract: OperationContract,
    /// 契约内容指纹
    pub contract_fingerprint: String,
    /// 输入 schema 内容指纹
    pub input_fingerprint: String,
    /// 输出 schema 内容指纹
    pub output_fingerprint: String,
    /// 执行体键（排空期/回滚期保留，供运行期解析同一执行体）
    pub handler: Option<String>,
}

impl OperationSnapshotEntry {
    pub fn from_contract(contract: &OperationContract) -> Self {
        Self {
            operation_ref: contract.id().to_string(),
            schema_version: contract.schema_version().to_string(),
            generated_schema_ref: contract.generated_schema_ref(),
            contract: contract.clone(),
            contract_fingerprint: contract.fingerprint(),
            input_fingerprint: contract.input_fingerprint(),
            output_fingerprint: contract.output_fingerprint(),
            handler: contract.handler.clone(),
        }
    }
}

/// 操作快照域（发布图快照内 `operationSnapshot`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OperationSnapshot {
    pub v: u32,
    #[serde(default)]
    pub contracts: std::collections::BTreeMap<String, OperationSnapshotEntry>,
    /// 发布时冻结的安全策略（运行期每次执行按当前策略与快照取更严格者）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_policy: Option<serde_json::Value>,
}

impl Default for OperationSnapshot {
    fn default() -> Self {
        Self {
            v: OPERATION_SNAPSHOT_VERSION,
            contracts: Default::default(),
            security_policy: None,
        }
    }
}

impl OperationSnapshot {
    /// 从发布图快照解析操作快照域；域缺失 → None；版本未知/结构非法 → Err。
    pub fn from_graph(graph: &serde_json::Value) -> Result<Option<Self>, String> {
        let Some(domain) = graph.get(OPERATION_SNAPSHOT_KEY) else {
            return Ok(None);
        };
        if domain.is_null() {
            return Ok(None);
        }
        let parsed: Self = serde_json::from_value(domain.clone())
            .map_err(|e| format!("operationSnapshot 结构非法: {e}"))?;
        if parsed.v > OPERATION_SNAPSHOT_VERSION {
            return Err(format!(
                "operationSnapshot 版本未知: v={}（当前支持 v<={OPERATION_SNAPSHOT_VERSION}）——fail-loud",
                parsed.v
            ));
        }
        Ok(Some(parsed))
    }

    pub fn resolve(&self, operation_ref: &str) -> Option<&OperationSnapshotEntry> {
        self.contracts.get(operation_ref)
    }

    pub fn insert(&mut self, contract: &OperationContract) {
        self.contracts.insert(
            contract.id().to_string(),
            OperationSnapshotEntry::from_contract(contract),
        );
    }
}

/// 按图的 `operationRef` 引用构建操作快照域。
///
/// **历史优先**：图内已带合法 `operationSnapshot` 时，既有条目一律保留
/// （恢复/回滚重发历史批 MUST NOT 被当前契约覆盖），只有快照缺失的引用
/// 才用当前 catalog 补齐。
pub fn build_operation_snapshot(
    graph: &serde_json::Value,
    catalog: Option<&OperationCatalog>,
) -> OperationSnapshot {
    let mut snapshot = OperationSnapshot::from_graph(graph)
        .ok()
        .flatten()
        .unwrap_or_default();
    if snapshot.security_policy.is_none() {
        snapshot.security_policy = graph
            .get("securityPolicy")
            .cloned()
            .filter(|value| !value.is_null());
    }
    let Some(nodes) = graph.get("nodes").and_then(|v| v.as_array()) else {
        return snapshot;
    };
    for node in nodes {
        let Some(operation_ref) = node
            .get("operationRef")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if snapshot.contracts.contains_key(operation_ref) {
            continue;
        }
        if let Some(catalog) = catalog {
            if let Some(contract) = catalog.resolve(operation_ref) {
                snapshot.insert(contract);
            }
        }
    }
    snapshot
}

/// 将当前图中引用的已解析操作契约（版本化 + 指纹）嵌入发布图快照
/// ——派生的不可变快照，不是第二份手工正本。
/// 发布快照模式：正常发布 MUST 重建（不信任图内既有快照）；
/// 版本恢复/回滚才保留历史契约。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotMode {
    /// 正常发布：从当前 catalog 重建（既有快照一律丢弃）
    Rebuild,
    /// 恢复/回滚：历史优先（既有条目保留），缺失引用才用 catalog 补齐
    PreserveHistory,
}

/// 正常发布用：**重建**操作快照（不信任图内既有 `operationSnapshot`）。
pub fn snapshot_graph(
    graph: &serde_json::Value,
    catalog: Option<&OperationCatalog>,
) -> serde_json::Value {
    snapshot_graph_with_mode(graph, catalog, SnapshotMode::Rebuild)
        .unwrap_or_else(|_| graph.clone())
}

/// 恢复/回滚用：历史快照优先，既有条目**不得**被当前契约覆盖；
/// 已有快照非法/版本未知 → fail-loud（不得静默当缺失重建）。
pub fn restore_snapshot_graph(
    graph: &serde_json::Value,
    catalog: Option<&OperationCatalog>,
) -> Result<serde_json::Value, String> {
    snapshot_graph_with_mode(graph, catalog, SnapshotMode::PreserveHistory)
}

/// 按模式写出操作快照域（发布快照派生产物）。
pub fn snapshot_graph_with_mode(
    graph: &serde_json::Value,
    catalog: Option<&OperationCatalog>,
    mode: SnapshotMode,
) -> Result<serde_json::Value, String> {
    let operation_snapshot = match mode {
        SnapshotMode::Rebuild => {
            let mut rebuilt = OperationSnapshot {
                v: OPERATION_SNAPSHOT_VERSION,
                contracts: Default::default(),
                security_policy: graph
                    .get("securityPolicy")
                    .cloned()
                    .filter(|value| !value.is_null()),
            };
            for (reference, contract) in referenced_contracts(graph, catalog) {
                if rebuilt.contracts.contains_key(&reference) {
                    continue;
                }
                rebuilt.insert(&contract);
            }
            rebuilt
        }
        SnapshotMode::PreserveHistory => {
            let mut snapshot = OperationSnapshot::from_graph(graph)?.unwrap_or_default();
            if snapshot.security_policy.is_none() {
                snapshot.security_policy = graph
                    .get("securityPolicy")
                    .cloned()
                    .filter(|value| !value.is_null());
            }
            for (reference, contract) in referenced_contracts(graph, catalog) {
                if snapshot.contracts.contains_key(&reference) {
                    continue;
                }
                snapshot.insert(&contract);
            }
            snapshot
        }
    };
    let mut out = graph.clone();
    // 旧批键（`operationContracts` 扁平表）已由版本化快照取代：写入时同时清除，
    // 避免同一事实两份表示（单源）。
    if let Some(obj) = out.as_object_mut() {
        obj.remove("operationContracts");
        obj.insert(
            OPERATION_SNAPSHOT_KEY.to_string(),
            serde_json::to_value(operation_snapshot).unwrap_or(serde_json::Value::Null),
        );
    }
    Ok(out)
}

/// 图内引用到的操作契约（去重；同一 id 只取首个）。
fn referenced_contracts(
    graph: &serde_json::Value,
    catalog: Option<&OperationCatalog>,
) -> Vec<(String, OperationContract)> {
    let mut out: Vec<(String, OperationContract)> = Vec::new();
    let Some(catalog) = catalog else {
        return out;
    };
    let Some(nodes) = graph.get("nodes").and_then(|v| v.as_array()) else {
        return out;
    };
    for node in nodes {
        let Some(reference) = node
            .get("operationRef")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if out.iter().any(|(id, _)| id == reference) {
            continue;
        }
        if let Some(contract) = catalog.resolve(reference) {
            out.push((reference.to_string(), contract.clone()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contract() -> OperationContract {
        serde_json::from_value(serde_json::json!({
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
            "outputs": [],
            "service": "orders-service",
            "endpoint": "/operations/submit-order",
            "handler": "submit_order",
            "execution": "service",
            "confirmation": "explicit"
        }))
        .expect("contract fixture")
    }

    #[test]
    fn parses_and_resolves_contract() {
        let catalog = OperationCatalog::from_contracts(vec![contract()]).expect("catalog");
        let resolved = catalog.resolve("submit-order").expect("resolved");
        assert_eq!(resolved.handler.as_deref(), Some("submit_order"));
        assert_eq!(resolved.confirmation, OperationConfirmation::Explicit);
        assert_eq!(catalog.list().len(), 1);
    }

    #[test]
    fn duplicate_operation_id_fails_closed() {
        assert!(OperationCatalog::from_contracts(vec![contract(), contract()]).is_err());
    }

    #[test]
    fn invalid_endpoint_fails_validation() {
        let mut invalid = contract();
        invalid.endpoint = Some("POST /bad".to_string());
        assert!(invalid.validate(Path::new("contracts.json")).is_err());
    }

    fn node() -> serde_json::Value {
        serde_json::json!({
            "id": "node-op",
            "type": OPERATION_NODE_TYPE,
            "operationRef": "submit-order",
            "inputBindings": {"orderId": {"from": "context", "path": "id"}}
        })
    }

    #[test]
    fn binding_validator_accepts_bound_contract() {
        let catalog = OperationCatalog::from_contracts(vec![contract()]).expect("catalog");
        assert!(validate_operation_bindings(&[node()], Some(&catalog)).is_empty());
    }

    #[test]
    fn binding_validator_reports_missing_and_unknown_refs() {
        let catalog = OperationCatalog::from_contracts(vec![contract()]).expect("catalog");
        let missing = serde_json::json!({
            "id": "node-missing",
            "type": OPERATION_NODE_TYPE,
            "operationRef": "submit-order",
            "inputBindings": {}
        });
        let unknown = serde_json::json!({
            "id": "node-unknown",
            "type": OPERATION_NODE_TYPE,
            "operationRef": "missing-operation",
            "inputBindings": {}
        });
        let findings = validate_operation_bindings(&[missing, unknown], Some(&catalog));
        assert!(findings.iter().any(|f| f.code == "OPERATION_INPUT_UNBOUND"));
        assert!(findings.iter().any(|f| f.code == "UNKNOWN_OPERATION"));
    }

    #[test]
    fn binding_validator_fails_closed_without_catalog() {
        let findings = validate_operation_bindings(&[node()], None);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].code, "OPERATION_CATALOG_UNAVAILABLE");
    }

    #[test]
    fn snapshot_embeds_versioned_contracts() {
        let catalog = OperationCatalog::from_contracts(vec![contract()]).expect("catalog");
        let graph = serde_json::json!({"nodes": [node()]});
        let snapshot = snapshot_graph(&graph, Some(&catalog));
        let domain = &snapshot[OPERATION_SNAPSHOT_KEY];
        assert_eq!(domain["v"], OPERATION_SNAPSHOT_VERSION);
        assert!(
            snapshot.get("operationContracts").is_none(),
            "旧扁平键 MUST 清除"
        );
        let entry = &domain["contracts"]["submit-order"];
        assert_eq!(entry["handler"], "submit_order");
        assert_eq!(entry["schema_version"], DEFAULT_SCHEMA_VERSION);
        assert_eq!(entry["generated_schema_ref"], "submit-order@v1");
        assert_eq!(entry["contract"]["inputs"][0]["name"]["camel"], "orderId");
        assert_eq!(
            entry["contract_fingerprint"].as_str().map(str::len),
            Some(64)
        );
        assert_ne!(entry["input_fingerprint"], entry["output_fingerprint"]);
        // 同一契约 → 稳定指纹；内容变更 → 指纹变更
        let mut changed = contract();
        changed.description = Some("changed".into());
        assert_ne!(
            entry["contract_fingerprint"].as_str().unwrap(),
            changed.fingerprint()
        );
    }

    #[test]
    fn snapshot_versioning_keeps_v1_and_uses_v2_for_new_publish() {
        let mut v2 = contract();
        v2.schema_version = Some("v2".into());
        v2.description = Some("v2 版契约".into());
        let v1_catalog = OperationCatalog::from_contracts(vec![contract()]).expect("v1 catalog");
        let v2_catalog = OperationCatalog::from_contracts(vec![v2.clone()]).expect("v2 catalog");
        let graph = serde_json::json!({"nodes": [node()]});

        let published_v1 = snapshot_graph(&graph, Some(&v1_catalog));
        let published_v2 = snapshot_graph(&graph, Some(&v2_catalog));

        let parsed_v1 = OperationSnapshot::from_graph(&published_v1)
            .expect("parse v1")
            .expect("v1 domain");
        let parsed_v2 = OperationSnapshot::from_graph(&published_v2)
            .expect("parse v2")
            .expect("v2 domain");

        let entry_v1 = parsed_v1.resolve("submit-order").expect("v1 entry");
        let entry_v2 = parsed_v2.resolve("submit-order").expect("v2 entry");
        assert_eq!(entry_v1.schema_version, "v1");
        assert_eq!(entry_v1.generated_schema_ref, "submit-order@v1");
        assert_eq!(entry_v2.schema_version, "v2");
        assert_eq!(entry_v2.generated_schema_ref, "submit-order@v2");
        assert_ne!(entry_v1.contract_fingerprint, entry_v2.contract_fingerprint);

        // v1 已发布实例仍读到 v1（快照自持契约内容 + 执行体键，不跟随 catalog 漂移）
        assert_eq!(
            entry_v1.contract.description.as_deref(),
            contract().description.as_deref()
        );
        assert_eq!(entry_v1.handler.as_deref(), Some("submit_order"));
        // 回滚（重发 v1 批）仍保留被引用 schema/执行体
        let rolled_back = OperationSnapshot::from_graph(&published_v1)
            .expect("parse rollback")
            .expect("rollback domain");
        assert_eq!(
            rolled_back
                .resolve("submit-order")
                .expect("rollback entry")
                .contract_fingerprint,
            entry_v1.contract_fingerprint
        );
    }

    #[test]
    fn unknown_snapshot_version_fails_loud() {
        let graph = serde_json::json!({
            OPERATION_SNAPSHOT_KEY: { "v": 99, "contracts": {} }
        });
        assert!(OperationSnapshot::from_graph(&graph).is_err());
    }

    #[test]
    fn invalid_operation_ref_and_binding_shapes_fail_publish() {
        let catalog = OperationCatalog::from_contracts(vec![contract()]).expect("catalog");
        // 非 operation 节点上的空串 / 非字符串 operationRef 一律拒绝（P2-6）
        let mut empty_ref = node();
        empty_ref["type"] = serde_json::json!("approval");
        empty_ref["operationRef"] = serde_json::json!("   ");
        let findings = validate_operation_bindings(&[empty_ref], Some(&catalog));
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].code, "OPERATION_REF_INVALID");

        let mut numeric_ref = node();
        numeric_ref["type"] = serde_json::json!("approval");
        numeric_ref["operationRef"] = serde_json::json!(42);
        let findings = validate_operation_bindings(&[numeric_ref], Some(&catalog));
        assert_eq!(findings[0].code, "OPERATION_REF_INVALID");

        // 绑定容器/targetRefs 形态与运行期同判据（P2-8）
        let mut bad_inputs = node();
        bad_inputs["inputBindings"] = serde_json::json!(["not-an-object"]);
        let findings = validate_operation_bindings(&[bad_inputs], Some(&catalog));
        assert!(findings
            .iter()
            .any(|f| f.code == "OPERATION_BINDINGS_MALFORMED"));

        let mut bad_targets = node();
        bad_targets["targetRefs"] = serde_json::json!({ "entity": "x" });
        let findings = validate_operation_bindings(&[bad_targets], Some(&catalog));
        assert!(findings
            .iter()
            .any(|f| f.code == "OPERATION_BINDINGS_MALFORMED"));
    }

    #[test]
    fn operation_ref_on_non_operation_node_fails_closed() {
        let catalog = OperationCatalog::from_contracts(vec![contract()]).expect("catalog");
        let mut wrong_type = node();
        wrong_type["type"] = serde_json::json!("approval");
        let findings = validate_operation_bindings(&[wrong_type], Some(&catalog));
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].code, "OPERATION_REF_ON_NON_OPERATION_NODE");

        let mut no_ref = node();
        no_ref.as_object_mut().unwrap().remove("operationRef");
        let findings = validate_operation_bindings(&[no_ref], Some(&catalog));
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].code, "OPERATION_REF_MISSING");
    }

    #[test]
    fn tolerant_loader_skips_malformed_service_and_keeps_valid() {
        let root = tempfile::tempdir().expect("tempdir");
        let services = root.path().join("Sources/Apps/Services");
        let valid = services.join("good/backend/generated/frontend/operations");
        let broken = services.join("bad/backend/generated/frontend/operations");
        std::fs::create_dir_all(&valid).expect("valid dir");
        std::fs::create_dir_all(&broken).expect("broken dir");
        std::fs::write(
            valid.join("contracts.json"),
            serde_json::to_string(&vec![contract()]).expect("json"),
        )
        .expect("valid contracts");
        std::fs::write(broken.join("contracts.json"), "{not-json").expect("broken contracts");
        let (catalog, errors) = OperationCatalog::load_from_ns_base_tolerant(root.path());
        assert!(catalog.resolve("submit-order").is_some());
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("bad"));
    }

    #[test]
    fn loads_contracts_from_namespace_service_generated_dir() {
        let root = tempfile::tempdir().expect("tempdir");
        let service = root
            .path()
            .join("Sources/Apps/Services/exchange-ingest/backend/generated/frontend/operations");
        std::fs::create_dir_all(&service).expect("operations dir");
        std::fs::write(
            service.join("contracts.json"),
            serde_json::to_string_pretty(&vec![contract()]).expect("json"),
        )
        .expect("contracts");
        let catalog = OperationCatalog::load_from_ns_base(root.path()).expect("load");
        assert!(catalog.resolve("submit-order").is_some());
        assert_eq!(catalog.list().len(), 1);
    }

    struct EchoHandler;

    #[async_trait::async_trait]
    impl OperationHandler for EchoHandler {
        async fn execute(
            &self,
            _contract: &OperationContract,
            _input: &serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({}))
        }
    }

    #[tokio::test]
    async fn registry_requires_registered_handler() {
        let contract = contract();
        let registry = OperationExecutionRegistry::default();
        assert!(registry
            .execute(&contract, &serde_json::json!({"orderId": "1"}))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn registry_executes_and_validates_input() {
        let registry = OperationExecutionRegistry::default();
        registry.register("submit_order", Arc::new(EchoHandler));
        let contract = contract();
        assert!(registry.contains("submit_order"));
        let output = registry
            .execute(
                &contract,
                &serde_json::json!({"orderId": "9007199254740993"}),
            )
            .await
            .expect("execute");
        assert_eq!(output, serde_json::json!({}));
        assert!(registry
            .execute(&contract, &serde_json::json!({}))
            .await
            .is_err());
    }

    /// 同键重复注册 = 覆盖（幂等）：按 worker 重入 NS 注册钩子不得堆叠句柄。
    #[tokio::test]
    async fn registry_duplicate_registration_overwrites() {
        let registry = OperationExecutionRegistry::default();
        registry.register("submit_order", Arc::new(EchoHandler));
        registry.register("submit_order", Arc::new(EchoHandler));
        assert_eq!(registry.len(), 1);
        let contract = contract();
        assert!(registry
            .execute(
                &contract,
                &serde_json::json!({"orderId": "9007199254740993"})
            )
            .await
            .is_ok());
    }

    /// 注册表句柄表可在多线程并发追加（NS 启动钩子与分发层共享同一实例）。
    #[test]
    fn registry_appends_from_multiple_threads() {
        let registry = Arc::new(OperationExecutionRegistry::default());
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let registry = registry.clone();
                std::thread::spawn(move || registry.register("submit_order", Arc::new(EchoHandler)))
            })
            .collect();
        for handle in handles {
            handle.join().expect("thread");
        }
        assert_eq!(registry.len(), 1);
        assert!(registry.contains("submit_order"));
    }
}
