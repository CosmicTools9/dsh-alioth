//! exchange-source 实体模型 — crud 模式（AliothDbEntity + 静态本体坐标）
//!
//! 列表 DTO 采用 allowlist（change `fix-cta-architecture-deepening` design D2）：
//! 只发布可证且不敏感的字段——配置原义（`settings.protocol/auth_type/path`）、
//! `settings.base_url` 的**布尔能力**（`hasBaseUrl`，不发布 URL 本体）、run `meta` 的
//! `scope` 与最近 probe 摘要（`lastProbe`，不含原始 outbound 错误）。
//! `settings` / `enc_fields` / 原始 `meta` / 系统审计列 MUST NOT 进入 DTO。

use base64::Engine as _;
use common::AliothError;
use crud::{AliothDbEntity, Identifiable};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// ExternalSystem → isahl.zc_id_protocol
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ExternalSystem {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    /// 接入协议（`settings.protocol` 配置原义；未配置 ⇒ None ⇒ 页面显式 unavailable）。
    pub protocol: Option<String>,
}

impl Identifiable for ExternalSystem {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ExternalSystem {
    fn table_name() -> &'static str {
        r#"isahl.zc_id_protocol"#
    }
    /// allowlist 投影：`settings` / `enc_fields` 原文与审计列不进入 DTO；
    /// 只取 `settings.protocol`（配置原义）。
    const SELECT_FIELDS: &'static str =
        r#"id, code, notice AS name, settings->>'protocol' AS protocol"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "external_system";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "external_systems";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("JB");
    const DK_FACTOR: Option<&'static str> = Some("GEA");
    const DK_FUNCTION: Option<&'static str> = Some("↑_HF");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateExternalSystemRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    pub settings: Option<serde_json::Value>,
    pub enc_fields: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateExternalSystemRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    pub settings: Option<serde_json::Value>,
    pub enc_fields: Option<serde_json::Value>,
}

/// DiscoveryRun → isahl."zc_id_oper-observe_prj"
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct DiscoveryRun {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[sqlx(rename = "subjectId")]
    #[serde(
        rename = "subjectId",
        alias = "subject_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub subject_id: Option<i64>,
    #[sqlx(rename = "operatorId")]
    #[serde(
        rename = "operatorId",
        alias = "operator_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub operator_id: Option<i64>,
    /// 扫描范围（`meta.scope`；仅创建时写入的范围，不是探测结果）。
    pub scope: Option<String>,
    /// 最近一次 probe 摘要（allowlist：`ok/statusCode/latencyMs/checkedAt/endpointCode`）。
    ///
    /// `None` = 从未探测（scope-only meta 仍是 never-run，页面 MUST NOT 以失败态渲染）；
    /// 原始 `meta` 与 outbound 错误文本 MUST NOT 进入 DTO。
    #[sqlx(rename = "lastProbe")]
    #[serde(rename = "lastProbe")]
    pub last_probe: Option<serde_json::Value>,
}

impl Identifiable for DiscoveryRun {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for DiscoveryRun {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_oper-observe_prj""#
    }
    /// allowlist 投影：`meta.scope` + 最近 probe 的允许键子集；`meta.error`（原始出向错误）与
    /// 审计列不进入 DTO。`lastProbe` 仅在**逐键形状/类型**成立时装配：`ok` boolean、
    /// `checkedAt` string；`statusCode/latencyMs` 允许 number 或 null（传输失败无响应）、
    /// `endpointCode` 允许 string 或 null——任一键缺失或类型不符 ⇒ 整体 NULL
    /// （不得把畸形值猜成业务状态；传输失败仍须与 never-run 可区分）。
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, qk_period AS period, fk_subject AS "subjectId", fk_operator AS "operatorId", CASE WHEN jsonb_typeof(meta) = 'object' THEN meta->>'scope' END AS scope, CASE WHEN jsonb_typeof(meta) = 'object' AND jsonb_typeof(meta->'ok') = 'boolean' AND jsonb_typeof(meta->'statusCode') IN ('number', 'null') AND jsonb_typeof(meta->'latencyMs') IN ('number', 'null') AND jsonb_typeof(meta->'checkedAt') = 'string' AND jsonb_typeof(meta->'endpointCode') IN ('string', 'null') THEN jsonb_build_object('ok', meta->'ok', 'statusCode', meta->'statusCode', 'latencyMs', meta->'latencyMs', 'checkedAt', meta->'checkedAt', 'endpointCode', meta->'endpointCode') END AS "lastProbe""#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "discovery_run";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "discovery_runs";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("JB");
    const DK_FACTOR: Option<&'static str> = Some("FRA");
    const DK_FUNCTION: Option<&'static str> = Some("↑_HF");
    const ROW_FILTER: &'static str = "(code IS NULL OR code NOT LIKE 'C4D-%')";
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateDiscoveryRunRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(
        rename = "subjectId",
        alias = "subject_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub subject_id: Option<i64>,
    #[serde(
        rename = "operatorId",
        alias = "operator_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub operator_id: Option<i64>,
    pub meta: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateDiscoveryRunRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(
        rename = "subjectId",
        alias = "subject_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub subject_id: Option<i64>,
    #[serde(
        rename = "operatorId",
        alias = "operator_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub operator_id: Option<i64>,
    pub meta: Option<serde_json::Value>,
}

/// ConnectionEndpoint → isahl."zc_id_prot-openapi_config"
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ConnectionEndpoint {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    /// 协议（`settings.protocol` 配置原义）。
    pub protocol: Option<String>,
    /// 路径（`settings.path` 配置原义）。
    pub path: Option<String>,
    /// 认证方式（`settings.auth_type` 配置原义；缺失 ⇒ None，不猜 `none`）。
    #[sqlx(rename = "authType")]
    #[serde(rename = "authType")]
    pub auth_type: Option<String>,
    /// 出向可执行能力：`settings.base_url` 去空白后非空（只发布布尔能力，不发布 URL 本体）。
    #[sqlx(rename = "hasBaseUrl")]
    #[serde(rename = "hasBaseUrl")]
    pub has_base_url: bool,
}

impl Identifiable for ConnectionEndpoint {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ConnectionEndpoint {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_prot-openapi_config""#
    }
    /// allowlist 投影：只取 `settings` 的 `protocol/path/auth_type/base_url`（后者降为布尔能力），
    /// `enc_fields` 与 URL 本体（可能含 userinfo/query 凭据）不进入 DTO。
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, settings->>'protocol' AS protocol, settings->>'path' AS path, settings->>'auth_type' AS "authType", COALESCE(btrim(settings->>'base_url') <> '', false) AS "hasBaseUrl""#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "connection_endpoint";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "connection_endpoints";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("JB");
    const DK_FACTOR: Option<&'static str> = Some("GEA");
    const DK_FUNCTION: Option<&'static str> = Some("↓_HF");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateConnectionEndpointRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub settings: Option<serde_json::Value>,
    pub enc_fields: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateConnectionEndpointRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub settings: Option<serde_json::Value>,
    pub enc_fields: Option<serde_json::Value>,
}

// ── 凭据写侧校验（Task 2 / Wave A）────────────────────────────────────────

/// `enc_fields` 平台密文的最小载荷：`nonce(12) ‖ ciphertext ‖ tag(16)`（`master-key` 口径）。
const ENC_MIN_PAYLOAD_BYTES: usize = 12 + 16;

/// 写侧校验：`enc_fields` 只接受平台合法 `enc:` 密文形态（明文/伪加密 fail-closed）。
///
/// 形态判定单源 = [`master_key::shape`]（纯函数，无需 keyring 初始化）：
/// - `enc:v2:<keyId>:<b64>` —— 平台当前产出形态（`system-config::crypto::encrypt` 写径）；
/// - `enc:<b64>` —— 遗留 v1 DB 密文（`master-key` 读侧级联兼容）；
/// - 其余一律拒绝：明文、空 `enc:`、非法 base64、短于 nonce+tag 的载荷、
///   `.env` 专用 shell CBC（`enc:<hex_iv>:<b64>`，Rust MUST NOT 解密 DB 载体）。
///
/// `null` / `{}` = 无凭证（合法）；非对象或非字符串值 = 400。
/// 错误文本只点名字段与原因，MUST NOT 回显提交值。
pub fn validate_encrypted_fields(input: &serde_json::Value) -> Result<(), AliothError> {
    match input {
        serde_json::Value::Null => Ok(()),
        serde_json::Value::Object(fields) => fields.iter().try_for_each(|(key, value)| {
            let Some(raw) = value.as_str() else {
                return Err(AliothError::BadRequest(format!(
                    "enc_fields.{key} MUST 为平台密文字符串（enc:v2:<keyId>:<base64>）"
                )));
            };
            validate_encrypted_value(raw).map_err(|reason| {
                AliothError::BadRequest(format!(
                    "enc_fields.{key} 不是平台合法密文（{reason}）：明文/伪加密形态拒绝入库"
                ))
            })
        }),
        _ => Err(AliothError::BadRequest(
            "enc_fields MUST 为对象（凭证键 → 平台合法密文）".to_string(),
        )),
    }
}

/// 单值形态判据（`enc:` 前缀强制 + 平台信封 + base64/最小载荷不变量）。
fn validate_encrypted_value(raw: &str) -> Result<(), &'static str> {
    if !raw.starts_with("enc:") {
        return Err("缺少 enc: 前缀");
    }
    match master_key::shape(raw) {
        master_key::Shape::V2 { key_id, payload } => {
            if key_id.is_empty() || payload.is_empty() {
                return Err("v2 信封结构残缺");
            }
            decode_ciphertext_payload(&payload)
        }
        master_key::Shape::GcmPrefixed(payload) => decode_ciphertext_payload(&payload),
        master_key::Shape::ShellCbc => Err(".env 专用 CBC 形态不得写入数据库凭证列"),
        master_key::Shape::GcmRaw(_) => Err("缺少 enc: 前缀"),
        master_key::Shape::Plain => Err("明文"),
    }
}

/// base64 载荷与最小长度（`master-key` 解密通道的同一不变量）。
fn decode_ciphertext_payload(payload: &str) -> Result<(), &'static str> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|_| "载荷非合法 base64")?;
    if bytes.len() < ENC_MIN_PAYLOAD_BYTES {
        return Err("载荷过短（不足 nonce+tag）");
    }
    Ok(())
}
