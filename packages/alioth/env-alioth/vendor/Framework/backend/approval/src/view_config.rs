//! 节点视图配置（动态表单/页面）——唯一读取、校验、快照与运行期投影实现。
//!
//! 配置正本 = 模型既有两张协议配置表（v10.0.82 起在册，继承 `zc_id_protocol`）：
//! - `isahl."zc_id_prot-form_config"`（协议-表单配置）
//! - `isahl."zc_id_prot-page_config"`（协议-页面配置）
//!
//! 载荷列 = `settings`（jsonb）。本模块**不建表、不加列**，也不引入第二套字段类型定义：
//! 描述符只引用节点绑定操作契约的字段名与有限分区集，字段类型/必填/引用端点仍由
//! `operation-contracts` 的生成契约与 `parseDtoMeta` 供给。
//!
//! 发布语义与 `operation_contract::OperationSnapshot` 一致：
//! - `Rebuild`（正常发布）从当前配置行重建；
//! - `PreserveHistory`（版本恢复/回滚）历史条目优先，仅缺失引用用当前配置补齐，
//!   既有快照非法 → fail-loud。
//!
//! 表缺失（旧模型库）→ `detected=false` + 空集，调用方 MUST NOT 视为错误。

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::operation_contract::{
    content_fingerprint, OperationCatalog, OperationContract, OperationSnapshot,
    OPERATION_SNAPSHOT_KEY,
};
use crate::scan::ScanFinding;

/// 发布快照内的视图配置域（与 `operationSnapshot` 并列）。
pub const VIEW_SNAPSHOT_KEY: &str = "viewSnapshot";
/// 视图快照结构版本。
pub const VIEW_SNAPSHOT_VERSION: u32 = 1;
/// 描述符支持的结构版本（`settings.v`）。
pub const VIEW_DESCRIPTOR_VERSION: u32 = 1;
/// 单个描述符体积上限（16 KiB）——超出拒绝，避免把配置表当数据表。
pub const MAX_DESCRIPTOR_BYTES: usize = 16 * 1024;

/// 配置族。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    Form,
    Page,
}

impl ViewKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Form => "form",
            Self::Page => "page",
        }
    }

    /// 模型既有配置表（引用标识符，代码内静态字面量）。
    pub fn table(self) -> &'static str {
        match self {
            Self::Form => "isahl.\"zc_id_prot-form_config\"",
            Self::Page => "isahl.\"zc_id_prot-page_config\"",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "form" => Some(Self::Form),
            "page" => Some(Self::Page),
            _ => None,
        }
    }
}

// ── 描述符（声明式、版本化） ─────────────────────────────────────────────

/// 表单字段覆盖项：只引用契约字段并覆盖展示属性，MUST NOT 携带类型定义。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FormFieldOverride {
    #[serde(rename = "ref")]
    pub field_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// 跨列（1 | 2）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<u8>,
    #[serde(default, rename = "readOnly", skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
}

/// 表单分组：字段顺序即渲染顺序。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FormGroup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<u8>,
}

/// 表单描述符（`zc_id_prot-form_config.settings`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FormDescriptor {
    pub v: u32,
    /// 可选：显式绑定操作；缺省 = 节点 `operationRef`。
    #[serde(
        default,
        rename = "operationRef",
        skip_serializing_if = "Option::is_none"
    )]
    pub operation_ref: Option<String>,
    #[serde(default)]
    pub groups: Vec<FormGroup>,
    #[serde(default)]
    pub fields: Vec<FormFieldOverride>,
}

/// 页面分区（有限集）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PageSection {
    /// `operation-form` | `operation-result` | `context-fields` | `component`
    pub kind: String,
    /// `operation-form` 的模式：`input`（可编辑）/ `output`（只读）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// `component` 分区：宿主编译期注册表中的组件 id。
    #[serde(
        default,
        rename = "componentRef",
        skip_serializing_if = "Option::is_none"
    )]
    pub component_ref: Option<String>,
    /// `component` 分区透传给渲染宿主的只读 props。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub props: Option<Value>,
    /// `context-fields` 分区：要展示的上下文字段名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,
}

/// 页面描述符（`zc_id_prot-page_config.settings`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PageDescriptor {
    pub v: u32,
    pub sections: Vec<PageSection>,
}

const PAGE_KINDS: [&str; 4] = [
    "operation-form",
    "operation-result",
    "context-fields",
    "component",
];

/// 描述符体积（序列化后字节数）。
fn descriptor_bytes(settings: &Value) -> usize {
    serde_json::to_string(settings)
        .map(|text| text.len())
        .unwrap_or(usize::MAX)
}

/// 解析表单描述符（结构 + 版本 + 体积）。错误文案直接可展示。
pub fn parse_form_descriptor(settings: &Value) -> Result<FormDescriptor, String> {
    if settings.is_null() {
        return Err("表单配置缺少 settings（描述符为空）".to_string());
    }
    if descriptor_bytes(settings) > MAX_DESCRIPTOR_BYTES {
        return Err(format!(
            "表单描述符超过体积上限 {} 字节",
            MAX_DESCRIPTOR_BYTES
        ));
    }
    let descriptor: FormDescriptor =
        serde_json::from_value(settings.clone()).map_err(|e| format!("表单描述符结构非法: {e}"))?;
    if descriptor.v != VIEW_DESCRIPTOR_VERSION {
        return Err(format!(
            "表单描述符版本不受支持: v={}（支持 v={}）",
            descriptor.v, VIEW_DESCRIPTOR_VERSION
        ));
    }
    Ok(descriptor)
}

/// 解析页面描述符（结构 + 版本 + 体积）。
pub fn parse_page_descriptor(settings: &Value) -> Result<PageDescriptor, String> {
    if settings.is_null() {
        return Err("页面配置缺少 settings（描述符为空）".to_string());
    }
    if descriptor_bytes(settings) > MAX_DESCRIPTOR_BYTES {
        return Err(format!(
            "页面描述符超过体积上限 {} 字节",
            MAX_DESCRIPTOR_BYTES
        ));
    }
    let descriptor: PageDescriptor =
        serde_json::from_value(settings.clone()).map_err(|e| format!("页面描述符结构非法: {e}"))?;
    if descriptor.v != VIEW_DESCRIPTOR_VERSION {
        return Err(format!(
            "页面描述符版本不受支持: v={}（支持 v={}）",
            descriptor.v, VIEW_DESCRIPTOR_VERSION
        ));
    }
    Ok(descriptor)
}

/// `input.<field>` / `output.<field>` 解析。
fn split_field_ref(reference: &str) -> Option<(&'static str, &str)> {
    let (side, name) = reference.trim().split_once('.')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    match side {
        "input" => Some(("input", name)),
        "output" => Some(("output", name)),
        _ => None,
    }
}

fn contract_field_sets(contract: &OperationContract) -> (HashSet<&str>, HashSet<&str>) {
    (
        contract
            .inputs
            .iter()
            .map(|field| field.name.camel.as_str())
            .collect(),
        contract
            .outputs
            .iter()
            .map(|field| field.name.camel.as_str())
            .collect(),
    )
}

fn validate_field_ref(
    reference: &str,
    contract: Option<&OperationContract>,
    seen: &mut HashSet<String>,
    errors: &mut Vec<String>,
) {
    let Some((side, name)) = split_field_ref(reference) else {
        errors.push(format!(
            "字段引用 '{reference}' 非法（形态 MUST 为 input.<field> 或 output.<field>）"
        ));
        return;
    };
    if !seen.insert(format!("{side}.{name}")) {
        errors.push(format!("字段引用 '{reference}' 重复出现"));
        return;
    }
    let Some(contract) = contract else {
        errors.push(format!(
            "字段引用 '{reference}' 无法校验：节点未绑定可解析的操作契约"
        ));
        return;
    };
    let (inputs, outputs) = contract_field_sets(contract);
    let hit = if side == "input" {
        inputs.contains(name)
    } else {
        outputs.contains(name)
    };
    if !hit {
        errors.push(format!(
            "字段引用 '{reference}' 不在操作 '{}' 的{side} 契约中",
            contract.id(),
            side = if side == "input" { "输入" } else { "输出" }
        ));
    }
}

/// 表单描述符语义校验（字段引用、跨列、分组）。
pub fn validate_form_descriptor(
    descriptor: &FormDescriptor,
    contract: Option<&OperationContract>,
) -> Vec<String> {
    let mut errors = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if descriptor.groups.is_empty() && descriptor.fields.is_empty() {
        errors.push("表单描述符至少需要一个分组或字段覆盖".to_string());
    }
    if let Some(columns) = descriptor
        .groups
        .iter()
        .filter_map(|group| group.columns)
        .find(|columns| *columns == 0 || *columns > 2)
    {
        errors.push(format!("分组 columns 非法: {columns}（允许 1 | 2）"));
    }
    for group in &descriptor.groups {
        if group.fields.is_empty() {
            errors.push("分组 fields 不得为空".to_string());
            continue;
        }
        for reference in &group.fields {
            validate_field_ref(reference, contract, &mut seen, &mut errors);
        }
    }
    for field in &descriptor.fields {
        if let Some(span) = field.span {
            if span == 0 || span > 2 {
                errors.push(format!(
                    "字段 '{}' span 非法: {span}（允许 1 | 2）",
                    field.field_ref
                ));
            }
        }
        // 覆盖项必须也出现在分组中（否则无可渲染位置）
        if !descriptor
            .groups
            .iter()
            .any(|group| group.fields.iter().any(|item| item == &field.field_ref))
        {
            errors.push(format!(
                "字段覆盖 '{}' 未出现在任何分组中（无可渲染位置）",
                field.field_ref
            ));
        }
    }
    errors
}

/// 页面描述符语义校验（分区集、组件引用、上下文字段）。
pub fn validate_page_descriptor(
    descriptor: &PageDescriptor,
    contract: Option<&OperationContract>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if descriptor.sections.is_empty() {
        errors.push("页面描述符至少需要一个分区".to_string());
    }
    for (idx, section) in descriptor.sections.iter().enumerate() {
        let kind = section.kind.trim();
        if !PAGE_KINDS.contains(&kind) {
            errors.push(format!(
                "分区[{idx}] kind '{kind}' 不受支持（允许 {}）",
                PAGE_KINDS.join(" / ")
            ));
            continue;
        }
        match kind {
            "operation-form" => {
                if contract.is_none() {
                    errors.push(format!(
                        "分区[{idx}] operation-form 需要节点绑定可解析的操作契约"
                    ));
                }
                match section.mode.as_deref().unwrap_or("input") {
                    "input" | "output" => {}
                    other => errors.push(format!(
                        "分区[{idx}] mode '{other}' 非法（允许 input / output）"
                    )),
                }
            }
            "operation-result" if contract.is_none() => {
                errors.push(format!(
                    "分区[{idx}] operation-result 需要节点绑定可解析的操作契约"
                ));
            }
            "operation-result" => {}
            "context-fields" => {
                let empty = section
                    .fields
                    .as_ref()
                    .map(|fields| fields.is_empty())
                    .unwrap_or(true);
                if empty {
                    errors.push(format!("分区[{idx}] context-fields 必须声明 fields"));
                }
            }
            "component" => {
                let component_ref = section
                    .component_ref
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default();
                if component_ref.is_empty() {
                    errors.push(format!(
                        "分区[{idx}] component 必须声明 componentRef（宿主编译期注册表 id）"
                    ));
                }
            }
            _ => {}
        }
    }
    errors
}

// ── 配置表读取与检测 ─────────────────────────────────────────────────────

/// 配置行（`settings` 保留原始 JSON，由调用方解析）。
#[derive(Debug, Clone)]
pub struct ViewConfigRow {
    pub code: String,
    pub notice: Option<String>,
    pub settings: Option<Value>,
}

/// 清单条目（不回传 `settings`：体积与信息面收敛）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewConfigSummary {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
}

/// 表存在性检测（旧模型库缺失时调用方降级为 `detected=false`）。
pub async fn detect_view_table(pool: &PgPool, kind: ViewKind) -> Result<bool, sqlx::Error> {
    let found: Option<(bool,)> = sqlx::query_as("SELECT to_regclass($1) IS NOT NULL")
        .bind(kind.table())
        .fetch_optional(pool)
        .await?;
    Ok(found.map(|row| row.0).unwrap_or(false))
}

/// 按 code 读取单行（`deleted_at IS NULL`）。
pub async fn load_view_config(
    pool: &PgPool,
    kind: ViewKind,
    code: &str,
) -> Result<Option<ViewConfigRow>, sqlx::Error> {
    let sql = match kind {
        ViewKind::Form => {
            r#"SELECT code, notice, settings FROM isahl."zc_id_prot-form_config" WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#
        }
        ViewKind::Page => {
            r#"SELECT code, notice, settings FROM isahl."zc_id_prot-page_config" WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#
        }
    };
    let row: Option<(String, Option<String>, Option<Value>)> = sqlx::query_as(sql)
        .bind(code.trim())
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|(code, notice, settings)| ViewConfigRow {
        code,
        notice,
        settings,
    }))
}

/// 列出可用配置（解析失败的行仍返回，带 `valid=false` 与原因，供设计器提示）。
pub async fn list_view_configs(
    pool: &PgPool,
    kind: ViewKind,
) -> Result<Vec<ViewConfigSummary>, sqlx::Error> {
    let sql = match kind {
        ViewKind::Form => {
            r#"SELECT code, notice, settings FROM isahl."zc_id_prot-form_config" WHERE deleted_at IS NULL ORDER BY code"#
        }
        ViewKind::Page => {
            r#"SELECT code, notice, settings FROM isahl."zc_id_prot-page_config" WHERE deleted_at IS NULL ORDER BY code"#
        }
    };
    let rows: Vec<(String, Option<String>, Option<Value>)> =
        sqlx::query_as(sql).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|(code, notice, settings)| {
            let settings = settings.unwrap_or(Value::Null);
            let parsed = match kind {
                ViewKind::Form => parse_form_descriptor(&settings).map(|d| d.v),
                ViewKind::Page => parse_page_descriptor(&settings).map(|d| d.v),
            };
            match parsed {
                Ok(version) => ViewConfigSummary {
                    code,
                    notice,
                    version: Some(version),
                    valid: true,
                    error: None,
                    fingerprint: Some(content_fingerprint(&settings)),
                },
                Err(error) => ViewConfigSummary {
                    code,
                    notice,
                    version: None,
                    valid: false,
                    error: Some(error),
                    fingerprint: Some(content_fingerprint(&settings)),
                },
            }
        })
        .collect())
}

// ── 快照 ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FormViewEntry {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    pub descriptor: FormDescriptor,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PageViewEntry {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    pub descriptor: PageDescriptor,
    pub fingerprint: String,
}

/// 发布图快照内的视图配置域。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ViewSnapshot {
    pub v: u32,
    #[serde(default)]
    pub forms: BTreeMap<String, FormViewEntry>,
    #[serde(default)]
    pub pages: BTreeMap<String, PageViewEntry>,
}

impl Default for ViewSnapshot {
    fn default() -> Self {
        Self {
            v: VIEW_SNAPSHOT_VERSION,
            forms: BTreeMap::new(),
            pages: BTreeMap::new(),
        }
    }
}

impl ViewSnapshot {
    pub fn is_empty(&self) -> bool {
        self.forms.is_empty() && self.pages.is_empty()
    }

    /// 从图快照解析视图域；域缺失 → None；版本未知/结构非法 → Err。
    pub fn from_graph(graph: &Value) -> Result<Option<Self>, String> {
        let Some(domain) = graph.get(VIEW_SNAPSHOT_KEY) else {
            return Ok(None);
        };
        if domain.is_null() {
            return Ok(None);
        }
        let parsed: Self = serde_json::from_value(domain.clone())
            .map_err(|e| format!("viewSnapshot 结构非法: {e}"))?;
        if parsed.v > VIEW_SNAPSHOT_VERSION {
            return Err(format!(
                "viewSnapshot 版本未知: v={}（当前支持 v<={}）——fail-loud",
                parsed.v, VIEW_SNAPSHOT_VERSION
            ));
        }
        Ok(Some(parsed))
    }
}

/// 解析节点视图引用（`view.formRef` / `view.pageRef`），非法形态也返回错误项。
struct NodeViewRefs {
    node_ref: Option<String>,
    operation_ref: Option<String>,
    form_ref: Option<String>,
    page_ref: Option<String>,
}

fn node_view_refs(node: &Value, idx: usize) -> (Option<NodeViewRefs>, Vec<ScanFinding>) {
    let node_ref = node
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| Some(idx.to_string()));
    let Some(view) = node.get("view") else {
        return (None, Vec::new());
    };
    if view.is_null() {
        return (None, Vec::new());
    }
    let mut findings = Vec::new();
    let Some(view) = view.as_object() else {
        findings.push(ScanFinding::error(
            "VIEW_CONFIG_MALFORMED",
            node_ref.clone(),
            "节点 'view' MUST 为 object（引用容器）".to_string(),
        ));
        return (None, findings);
    };
    if view.contains_key("fields") || view.contains_key("schema") || view.contains_key("component")
    {
        findings.push(ScanFinding::error(
            "VIEW_CONFIG_INLINE_DEFINITION",
            node_ref.clone(),
            "节点 'view' MUST 只保存 formRef/pageRef 引用，MUST NOT 内嵌字段定义或组件实现"
                .to_string(),
        ));
    }
    let read_ref = |key: &str| -> (Option<String>, Option<ScanFinding>) {
        match view.get(key) {
            None | Some(Value::Null) => (None, None),
            Some(Value::String(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    (
                        None,
                        Some(ScanFinding::error(
                            "VIEW_CONFIG_REF_INVALID",
                            node_ref.clone(),
                            format!("节点 view.{key} 不得为空字符串"),
                        )),
                    )
                } else {
                    (Some(trimmed.to_string()), None)
                }
            }
            Some(_) => (
                None,
                Some(ScanFinding::error(
                    "VIEW_CONFIG_REF_INVALID",
                    node_ref.clone(),
                    format!("节点 view.{key} MUST 为字符串"),
                )),
            ),
        }
    };
    let (form_ref, form_err) = read_ref("formRef");
    let (page_ref, page_err) = read_ref("pageRef");
    findings.extend(form_err);
    findings.extend(page_err);
    let operation_ref = node
        .get("operationRef")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if form_ref.is_some() && operation_ref.is_none() {
        findings.push(ScanFinding::error(
            "VIEW_CONFIG_OPERATION_MISSING",
            node_ref.clone(),
            "view.formRef 需要节点绑定 operationRef（表单字段引用必须可校验）".to_string(),
        ));
    }
    (
        Some(NodeViewRefs {
            node_ref,
            operation_ref,
            form_ref,
            page_ref,
        }),
        findings,
    )
}

/// 解析并构建视图快照（发布/恢复共用）；同时返回全部校验发现。
pub async fn resolve_views(
    pool: &PgPool,
    nodes: &[Value],
    catalog: Option<&OperationCatalog>,
) -> (ViewSnapshot, Vec<ScanFinding>) {
    let mut snapshot = ViewSnapshot::default();
    let mut findings = Vec::new();
    for (idx, node) in nodes.iter().enumerate() {
        let (refs, mut node_findings) = node_view_refs(node, idx);
        findings.append(&mut node_findings);
        let Some(refs) = refs else { continue };
        if refs.form_ref.is_none() && refs.page_ref.is_none() {
            continue;
        }
        let contract = match (&refs.operation_ref, catalog) {
            (Some(reference), Some(catalog)) => catalog.resolve(reference),
            (Some(_), None) => {
                findings.push(ScanFinding::error(
                    "OPERATION_CATALOG_UNAVAILABLE",
                    refs.node_ref.clone(),
                    "节点视图配置无法校验：当前 NS 未装载操作契约".to_string(),
                ));
                None
            }
            (None, _) => None,
        };
        if let Some(form_ref) = &refs.form_ref {
            match load_view_config(pool, ViewKind::Form, form_ref).await {
                Ok(Some(row)) => {
                    match parse_form_descriptor(row.settings.as_ref().unwrap_or(&Value::Null)) {
                        Ok(descriptor) => {
                            let mut errors = validate_form_descriptor(&descriptor, contract);
                            if let Some(declared) = descriptor
                                .operation_ref
                                .as_deref()
                                .map(str::trim)
                                .filter(|value| !value.is_empty())
                            {
                                if refs.operation_ref.as_deref() != Some(declared) {
                                    errors.push(format!(
                                    "表单描述符 operationRef '{declared}' 与节点 operationRef '{:?}' 不一致",
                                    refs.operation_ref
                                ));
                                }
                            }
                            if errors.is_empty() {
                                snapshot.forms.insert(
                                    form_ref.clone(),
                                    FormViewEntry {
                                        code: row.code.clone(),
                                        notice: row.notice.clone(),
                                        fingerprint: content_fingerprint(
                                            row.settings.as_ref().unwrap_or(&Value::Null),
                                        ),
                                        descriptor,
                                    },
                                );
                            } else {
                                for error in errors {
                                    findings.push(ScanFinding::error(
                                        "VIEW_CONFIG_INVALID",
                                        refs.node_ref.clone(),
                                        format!("表单配置 '{form_ref}': {error}"),
                                    ));
                                }
                            }
                        }
                        Err(error) => findings.push(ScanFinding::error(
                            "VIEW_CONFIG_INVALID",
                            refs.node_ref.clone(),
                            format!("表单配置 '{form_ref}': {error}"),
                        )),
                    }
                }
                Ok(None) => findings.push(ScanFinding::error(
                    "VIEW_CONFIG_UNKNOWN",
                    refs.node_ref.clone(),
                    format!("表单配置引用不存在或已删除: {form_ref}"),
                )),
                Err(error) => findings.push(ScanFinding::error(
                    "VIEW_CONFIG_LOAD_FAILED",
                    refs.node_ref.clone(),
                    format!("表单配置 '{form_ref}' 读取失败: {error}"),
                )),
            }
        }
        if let Some(page_ref) = &refs.page_ref {
            match load_view_config(pool, ViewKind::Page, page_ref).await {
                Ok(Some(row)) => {
                    match parse_page_descriptor(row.settings.as_ref().unwrap_or(&Value::Null)) {
                        Ok(descriptor) => {
                            let errors = validate_page_descriptor(&descriptor, contract);
                            if errors.is_empty() {
                                snapshot.pages.insert(
                                    page_ref.clone(),
                                    PageViewEntry {
                                        code: row.code.clone(),
                                        notice: row.notice.clone(),
                                        fingerprint: content_fingerprint(
                                            row.settings.as_ref().unwrap_or(&Value::Null),
                                        ),
                                        descriptor,
                                    },
                                );
                            } else {
                                for error in errors {
                                    findings.push(ScanFinding::error(
                                        "VIEW_CONFIG_INVALID",
                                        refs.node_ref.clone(),
                                        format!("页面配置 '{page_ref}': {error}"),
                                    ));
                                }
                            }
                        }
                        Err(error) => findings.push(ScanFinding::error(
                            "VIEW_CONFIG_INVALID",
                            refs.node_ref.clone(),
                            format!("页面配置 '{page_ref}': {error}"),
                        )),
                    }
                }
                Ok(None) => findings.push(ScanFinding::error(
                    "VIEW_CONFIG_UNKNOWN",
                    refs.node_ref.clone(),
                    format!("页面配置引用不存在或已删除: {page_ref}"),
                )),
                Err(error) => findings.push(ScanFinding::error(
                    "VIEW_CONFIG_LOAD_FAILED",
                    refs.node_ref.clone(),
                    format!("页面配置 '{page_ref}' 读取失败: {error}"),
                )),
            }
        }
    }
    (snapshot, findings)
}

/// 把视图快照域写入图 JSON（无引用时不写域，图 JSON 不增节点字段）。
pub fn attach_view_snapshot(graph: &Value, snapshot: &ViewSnapshot) -> Value {
    let mut out = graph.clone();
    let Some(object) = out.as_object_mut() else {
        return out;
    };
    if snapshot.is_empty() {
        object.remove(VIEW_SNAPSHOT_KEY);
        return out;
    }
    object.insert(
        VIEW_SNAPSHOT_KEY.to_string(),
        serde_json::to_value(snapshot).unwrap_or(Value::Null),
    );
    out
}

/// 合并历史快照（`PreserveHistory` 语义：历史条目优先，缺失引用由当前解析补齐；
/// 既有域非法 → fail-loud）。
pub fn merge_preserving_history(
    graph: &Value,
    resolved: &ViewSnapshot,
) -> Result<ViewSnapshot, String> {
    let Some(existing) = ViewSnapshot::from_graph(graph)? else {
        return Ok(resolved.clone());
    };
    let mut merged = existing;
    for (code, entry) in &resolved.forms {
        merged
            .forms
            .entry(code.clone())
            .or_insert_with(|| entry.clone());
    }
    for (code, entry) in &resolved.pages {
        merged
            .pages
            .entry(code.clone())
            .or_insert_with(|| entry.clone());
    }
    Ok(merged)
}

// ── 运行期投影 ──────────────────────────────────────────────────────────

fn contract_summaries(graph: &Value, operation_ref: Option<&str>) -> Vec<Value> {
    let Some(reference) = operation_ref else {
        return Vec::new();
    };
    let snapshot_value = graph
        .get(OPERATION_SNAPSHOT_KEY)
        .cloned()
        .unwrap_or(Value::Null);
    let Ok(Some(snapshot)) = OperationSnapshot::from_graph(&snapshot_value) else {
        return Vec::new();
    };
    let Some(entry) = snapshot.resolve(reference) else {
        return Vec::new();
    };
    vec![json!({
        "operationRef": entry.operation_ref,
        "schemaRef": entry.generated_schema_ref,
        "schemaVersion": entry.schema_version,
        "fingerprint": entry.contract_fingerprint,
        "inputs": entry.contract.inputs,
        "outputs": entry.contract.outputs,
    })]
}

/// 当前节点的运行期渲染投影（详情端点消费）。
///
/// 返回 `None` = 节点无视图引用（前端保持既有字段平表）；
/// 返回 `Some` 时缺失的配置项以 `null` 表达，前端 MUST fail-closed 展示原因。
pub fn render_for_node(graph: &Value, node: &Value) -> Option<Value> {
    let view = node.get("view")?.as_object()?;
    let form_ref = view
        .get("formRef")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let page_ref = view
        .get("pageRef")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if form_ref.is_none() && page_ref.is_none() {
        return None;
    }
    let operation_ref = node
        .get("operationRef")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let snapshot = ViewSnapshot::from_graph(graph).ok().flatten();
    let form = form_ref.map(|code| {
        snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.forms.get(code).cloned())
            .map(|entry| serde_json::to_value(entry).unwrap_or(Value::Null))
            .unwrap_or(Value::Null)
    });
    let page = page_ref.map(|code| {
        snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.pages.get(code).cloned())
            .map(|entry| serde_json::to_value(entry).unwrap_or(Value::Null))
            .unwrap_or(Value::Null)
    });
    Some(json!({
        "nodeId": node.get("id").cloned().unwrap_or(Value::Null),
        "nodeLabel": node.get("label").cloned().unwrap_or(Value::Null),
        "operationRef": operation_ref,
        "formRef": form_ref,
        "pageRef": page_ref,
        "form": form,
        "page": page,
        "contracts": contract_summaries(graph, operation_ref),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation_contract::OperationFieldContract;

    fn contract(inputs: &[&str], outputs: &[&str]) -> OperationContract {
        let field = |name: &str| OperationFieldContract {
            name: crate::operation_contract::OperationFieldName {
                raw: name.to_string(),
                snake: name.to_string(),
                camel: name.to_string(),
                pascal: name.to_string(),
            },
            field_type: json!("Text"),
            description: None,
            nullable: false,
        };
        OperationContract {
            name: crate::operation_contract::OperationName {
                raw: "op".into(),
                snake: "op".into(),
                camel: "op".into(),
                pascal: "Op".into(),
                kebab: "op".into(),
            },
            description: None,
            inputs: inputs.iter().map(|name| field(name)).collect(),
            outputs: outputs.iter().map(|name| field(name)).collect(),
            service: None,
            endpoint: None,
            handler: Some("handler".into()),
            execution: Default::default(),
            confirmation: Default::default(),
            schema_version: None,
        }
    }

    #[test]
    fn form_descriptor_requires_known_fields() {
        let settings = json!({
            "v": 1,
            "groups": [{ "title": "基本信息", "fields": ["input.amount", "input.orderNo"] }]
        });
        let descriptor = parse_form_descriptor(&settings).expect("descriptor");
        let contract = contract(&["amount", "orderNo"], &["billNo"]);
        assert!(validate_form_descriptor(&descriptor, Some(&contract)).is_empty());

        let bad = json!({ "v": 1, "groups": [{ "fields": ["input.missing"] }] });
        let descriptor = parse_form_descriptor(&bad).expect("descriptor");
        let errors = validate_form_descriptor(&descriptor, Some(&contract));
        assert!(errors.iter().any(|error| error.contains("input.missing")));
    }

    #[test]
    fn form_descriptor_rejects_unknown_version_and_shape() {
        assert!(parse_form_descriptor(&json!({ "v": 2, "groups": [] }))
            .unwrap_err()
            .contains("版本不受支持"));
        // 内联类型定义（MUST NOT 存在第二份字段描述）被 deny_unknown_fields 拒绝
        assert!(parse_form_descriptor(&json!({
            "v": 1,
            "groups": [{ "fields": ["input.amount"] }],
            "fields": [{ "ref": "input.amount", "type": "Text" }]
        }))
        .is_err());
    }

    #[test]
    fn form_descriptor_rejects_duplicate_and_orphan_override() {
        let settings = json!({
            "v": 1,
            "groups": [{ "fields": ["input.amount", "input.amount"] }],
            "fields": [{ "ref": "input.billNo" }]
        });
        let descriptor = parse_form_descriptor(&settings).expect("descriptor");
        let contract = contract(&["amount"], &["billNo"]);
        let errors = validate_form_descriptor(&descriptor, Some(&contract));
        assert!(errors.iter().any(|error| error.contains("重复")));
        assert!(errors
            .iter()
            .any(|error| error.contains("未出现在任何分组")));
    }

    #[test]
    fn page_descriptor_kinds_are_closed_set() {
        let good = json!({
            "v": 1,
            "sections": [
                { "kind": "operation-form", "mode": "input" },
                { "kind": "operation-result" },
                { "kind": "context-fields", "fields": ["orderNo"] },
                { "kind": "component", "componentRef": "wz.waybill.detail" }
            ]
        });
        let descriptor = parse_page_descriptor(&good).expect("descriptor");
        let contract = contract(&["amount"], &["billNo"]);
        assert!(validate_page_descriptor(&descriptor, Some(&contract)).is_empty());

        let bad = json!({ "v": 1, "sections": [{ "kind": "raw-html" }] });
        let descriptor = parse_page_descriptor(&bad).expect("descriptor");
        let errors = validate_page_descriptor(&descriptor, Some(&contract));
        assert!(errors.iter().any(|error| error.contains("raw-html")));
    }

    #[test]
    fn render_projection_reads_snapshot() {
        let settings = json!({ "v": 1, "groups": [{ "fields": ["input.amount"] }] });
        let descriptor = parse_form_descriptor(&settings).unwrap();
        let mut snapshot = ViewSnapshot::default();
        snapshot.forms.insert(
            "wz-form".into(),
            FormViewEntry {
                code: "wz-form".into(),
                notice: Some("报销单".into()),
                descriptor,
                fingerprint: content_fingerprint(&settings),
            },
        );
        let graph = attach_view_snapshot(
            &json!({
                "nodes": [{
                    "id": "1",
                    "type": "operation",
                    "label": "财务复核",
                    "operationRef": "wz.bill.confirm",
                    "view": { "formRef": "wz-form" }
                }]
            }),
            &snapshot,
        );
        let node = graph["nodes"][0].clone();
        let render = render_for_node(&graph, &node).expect("render");
        assert_eq!(render["formRef"], "wz-form");
        assert_eq!(render["form"]["descriptor"]["v"], 1);
        assert!(render_for_node(&graph, &json!({ "id": "2", "label": "无视图" })).is_none());
    }

    #[test]
    fn preserve_history_keeps_existing_entries() {
        let settings = json!({ "v": 1, "groups": [{ "fields": ["input.amount"] }] });
        let descriptor = parse_form_descriptor(&settings).unwrap();
        let mut existing = ViewSnapshot::default();
        existing.forms.insert(
            "wz-form".into(),
            FormViewEntry {
                code: "wz-form".into(),
                notice: Some("v1 内容".into()),
                descriptor: descriptor.clone(),
                fingerprint: "v1".into(),
            },
        );
        let graph = attach_view_snapshot(&json!({ "nodes": [] }), &existing);
        let mut resolved = ViewSnapshot::default();
        resolved.forms.insert(
            "wz-form".into(),
            FormViewEntry {
                code: "wz-form".into(),
                notice: Some("v2 内容".into()),
                descriptor,
                fingerprint: "v2".into(),
            },
        );
        let merged = merge_preserving_history(&graph, &resolved).expect("merge");
        assert_eq!(merged.forms["wz-form"].fingerprint, "v1");
    }

    #[test]
    fn preserve_history_fails_loud_on_unknown_version() {
        let graph = json!({
            "viewSnapshot": { "v": VIEW_SNAPSHOT_VERSION + 1, "forms": {}, "pages": {} }
        });
        let error = merge_preserving_history(&graph, &ViewSnapshot::default()).unwrap_err();
        assert!(error.contains("版本未知"), "unexpected: {error}");
    }

    #[test]
    fn inline_definition_in_node_view_is_rejected() {
        let (refs, findings) = node_view_refs(
            &json!({
                "id": "1",
                "type": "operation",
                "operationRef": "op",
                "view": { "formRef": "f", "fields": [{ "ref": "input.amount" }] }
            }),
            0,
        );
        assert!(refs.is_some());
        assert!(
            findings
                .iter()
                .any(|finding| finding.code == "VIEW_CONFIG_INLINE_DEFINITION"),
            "expected inline-definition finding"
        );
    }

    #[test]
    fn form_ref_without_operation_ref_is_rejected() {
        let (_, findings) = node_view_refs(
            &json!({ "id": "2", "type": "approval", "view": { "formRef": "f" } }),
            1,
        );
        assert!(findings
            .iter()
            .any(|finding| finding.code == "VIEW_CONFIG_OPERATION_MISSING"));
    }

    #[test]
    fn attach_skips_empty_domain() {
        let graph = json!({ "nodes": [] });
        let attached = attach_view_snapshot(&graph, &ViewSnapshot::default());
        assert!(attached.get(VIEW_SNAPSHOT_KEY).is_none());
    }
}
