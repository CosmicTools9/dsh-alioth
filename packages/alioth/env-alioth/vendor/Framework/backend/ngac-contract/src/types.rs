use serde::{Deserialize, Serialize};

/// NGAC Policy Decision Point check request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdpCheckRequest {
    #[serde(with = "common::serde_zuid")]
    pub user_id: i64,
    pub resource: String,
    pub action: String,
}

/// NGAC Policy Decision Point check response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdpCheckResponse {
    pub permitted: bool,
    pub reason: String,
    /// 本次判决触发的义务算子（NGAC_SPEC §2.6；wire-obligations-into-pep-audit）：
    /// PDP 侧求值随判决下发——PEP 审计行落 `obligations_triggered`（与 SSO 决策审计
    /// 同源对称）；旧 PDP 无此字段 ⇒ 反序列化为空（additive）。
    #[serde(default)]
    pub obligations: Vec<String>,
}

/// NGAC decision batch check request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdpCheckBatchRequest {
    #[serde(with = "common::serde_zuid")]
    pub user_id: i64,
    pub checks: Vec<CheckItem>,
}

/// Single check item for batch requests.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckItem {
    pub resource: String,
    pub action: String,
}

/// NGAC decision batch check response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdpCheckBatchResponse {
    pub results: Vec<PdpCheckResponse>,
}

/// Error type for NGAC contract operations.
#[derive(Debug, thiserror::Error)]
pub enum NgacError {
    #[error("HTTP request failed: {0}")]
    HttpError(String),
    #[error("Serialization failed: {0}")]
    SerializationError(String),
    #[error("Invalid response: {0}")]
    InvalidResponse(String),
    #[error("Service unavailable: {0}")]
    ServiceUnavailable(String),
}

/// NGAC list/query request — retrieves visible resource IDs for row-level filtering.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdpListRequest {
    #[serde(with = "common::serde_zuid")]
    pub user_id: i64,
    pub resource_type: String,
    pub action: String,
}

/// NGAC list/query response — contains visible resource IDs for RLS.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdpListResponse {
    pub permitted: bool,
    pub reason: String,
    /// Resource IDs the user can access. `None` means all resources visible.
    #[serde(with = "common::serde_zuid::opt_seq")]
    pub visible_ids: Option<Vec<i64>>,
    /// 判决执行参数载荷（add-ngac-decision-params）：行级/字段级范围。
    /// `None` = 无参数（语义与既有 visible_ids 路径逐字一致；旧 PDP 不下发 ⇒ 反序列化为 None）；
    /// deny 判决 ⇒ MUST 为 None（不携带放行性参数）。装配位 = Gateway PEP
    /// （注册表钉死参数 ⊕ 本载荷预留位，每请求即时合并零缓存）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<ngac_decision::params::DecisionParams>,
}

/// 单次业务请求所需的完整实时判定输入。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdpEvaluateRequest {
    #[serde(with = "common::serde_zuid")]
    pub user_id: i64,
    pub decision: CheckItem,
    pub list_types: Vec<String>,
    pub columns: bool,
    /// 属权点查表参覆盖（resource_type → 物理表，如 `contracts → zc_id_contract`）。
    ///
    /// 来源 = Gateway 组合根注册表（含 ns 接线；SSO 侧注册表只见平台默认集，
    /// ns 类型缺位 ⇒ 全继承族扫描——change narrow-ngac-ownership-hot-path）。
    /// 空映射/缺字段 = 旧行为（SSO 自有注册表 → NULL 回退）；仅影响点查目标表
    /// （性能路径），不改变判定语义。
    #[serde(default)]
    pub resource_tables: std::collections::HashMap<String, String>,
}

/// 与请求顺序一致的实时判定结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdpEvaluateResponse {
    pub decision: PdpCheckResponse,
    pub lists: Vec<PdpListResponse>,
    #[serde(default)]
    pub list_errors: Vec<Option<String>>,
    pub columns: Option<PdpColumnsResponse>,
    #[serde(default)]
    pub columns_error: Option<String>,
}

/// NGAC 列级授权请求——查询用户对某资源类型可访问的列集合。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdpColumnsRequest {
    #[serde(with = "common::serde_zuid")]
    pub user_id: i64,
    pub resource_type: String,
}

/// NGAC 列级授权响应。
///
/// `columns`: 用户被授权读取的列（DTO 字段名）。`["*"]` 表示全部列（通配/无列级策略）。
/// 授权语义来自 association 的 `read:{col}`（具体列）与 `read:*`（通配）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdpColumnsResponse {
    pub permitted: bool,
    pub reason: String,
    /// 授权列集合（DTO 字段名）；`["*"]` 表示全部
    pub columns: Vec<String>,
}
