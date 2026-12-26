//! 交换本体共享读层——静态 Framework 产物的索引、检索与关系判定。
//!
//! **执行期共用**：OMP / AppAgent / EmpAgent 与模型中心读取同一组 Framework 产物；
//! 模型中心 `/exchange-ontology/*` 只是本 crate 的 HTTP 适配，不是第二份数据。
//! 任何消费方 MUST NOT 各自复制解析/判定逻辑。
//!
//! 数据面（单一来源，全部为 Framework 静态产物）：
//! - `Framework/backend/runtime-contract/exchange-model-snapshot.json`：概念/关系拓扑/语义/维度；
//! - `Framework/backend/crud/relation-index.tsv`：关系 card/junction/两端键/data_type；
//! - `Framework/backend/crud/semantic-index.tsv`：description/terms/enums。
//!
//! 不读 `isahl_meta` 取模型事实，不写任何表；三件产物由模型发布链
//! `finalize_release` 同批刷新，`CachedOntology` 按 mtime 失效（刷新后无需重启）。
//!
//! 关系判定只做结构推演：`fk` 可对给定左右键值做相等判定；`r`/`rr` 生成
//! `EXISTS` SQL 供数据面复跑，不执行任意用户 SQL。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use runtime_contract::exchange::{CoordinateAxis, GraphProjection, GraphQuery, ModelSnapshot};

mod contract_graph;
pub use contract_graph::{
    contract_graph, ContractGraph, ContractGraphEdge, ContractGraphNode, ContractGraphProperty,
    CONTRACT_SCHEMA_REL,
};

mod exchange_package;
pub use exchange_package::{
    bound_package_graph, bound_package_jsonld, bound_package_turtle, exchange_act_graph,
    exchange_act_jsonld, exchange_act_turtle, external_package_graph, external_package_jsonld,
    external_package_turtle, to_jsonld, to_turtle, EXCHANGE_CONTEXT_URL, EXCHANGE_INSTANCE_BASE,
    PACKAGE_RDF_VERSION,
};

mod graph;
pub use graph::validate_graph_query;
pub use graph::ProjectGraphError;
mod semantic_packet;
pub use semantic_packet::{
    validate_semantic_packet_json, validate_semantic_packet_value, SemanticPacket,
    SemanticPacketValidation, ValidationViolation, PACKET_VERSION, VALIDATOR_ID,
};

impl ExchangeOntology {
    /// 发布本体图：只消费 snapshot / relation-index / semantic-index。
    ///
    /// 参数/游标错误与不可解析的图事实返回可读字符串；静态产物不可用由加载
    /// [`ExchangeOntology`] 的调用方处理。
    pub fn project_graph(
        &self,
        query: &GraphQuery,
    ) -> std::result::Result<GraphProjection, ProjectGraphError> {
        graph::project_typed(self, query)
    }
}

const SNAPSHOT_REL: &str = "Framework/backend/runtime-contract/exchange-model-snapshot.json";
const RELATION_INDEX_REL: &str = "Framework/backend/crud/relation-index.tsv";
const SEMANTIC_INDEX_REL: &str = "Framework/backend/crud/semantic-index.tsv";

const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 500;
const DEFAULT_QUERY_LIMIT: usize = 20;
const MAX_QUERY_LIMIT: usize = 100;

#[cfg(feature = "embedded")]
const EMBEDDED_SNAPSHOT: &str = include_str!("../../runtime-contract/exchange-model-snapshot.json");
#[cfg(feature = "embedded")]
const EMBEDDED_RELATION_INDEX: &str = include_str!("../../crud/relation-index.tsv");
#[cfg(feature = "embedded")]
const EMBEDDED_SEMANTIC_INDEX: &str = include_str!("../../crud/semantic-index.tsv");

// ---------------------------------------------------------------------------
// 静态产物解析
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactStamp {
    pub path: PathBuf,
    pub modified: SystemTime,
    pub bytes: u64,
}

#[derive(Debug, Clone)]
struct RelationDetail {
    source: String,
    rel: String,
    card: String,
    kind: String,
    target: String,
    local_key: String,
    target_key: String,
    junction_table: String,
    junction_left_key: String,
    junction_right_key: String,
    local_array: String,
    data_type: String,
}

impl RelationDetail {
    fn mechanism(&self) -> &'static str {
        match self.kind.as_str() {
            "Forward" | "ArrayFk" => "fk",
            "Reverse" => "rr",
            "Junction" => "r",
            _ => "r",
        }
    }

    fn local_key_or_id(&self) -> &str {
        default_key(&self.local_key, "id")
    }

    fn local_array(&self) -> Option<&str> {
        non_dash(&self.local_array)
    }

    fn target_key_or_id(&self) -> &str {
        default_key(&self.target_key, "id")
    }

    fn junction_left(&self) -> &str {
        default_key(&self.junction_left_key, "ref_left")
    }

    fn junction_right(&self) -> &str {
        default_key(&self.junction_right_key, "ref_right")
    }

    fn junction(&self) -> Option<&str> {
        non_dash(&self.junction_table)
    }

    fn data_type(&self) -> Option<&str> {
        non_dash(&self.data_type)
    }
}

fn default_key<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() || value == "-" {
        fallback
    } else {
        value
    }
}

fn non_dash(value: &str) -> Option<&str> {
    if value.is_empty() || value == "-" {
        None
    } else {
        Some(value)
    }
}

#[derive(Debug, Clone)]
struct SemanticDetail {
    description: String,
    source_level: String,
    terms: Vec<TermView>,
    enum_values: Vec<EnumValueView>,
}

pub struct ExchangeOntology {
    snapshot: ModelSnapshot,
    stamps: Vec<ArtifactStamp>,
    relation_details: HashMap<String, RelationDetail>,
    semantic_details: HashMap<(String, String), SemanticDetail>,
    concept_index: HashMap<String, usize>,
    children: HashMap<String, Vec<String>>,
    lifecycle: HashSet<String>,
    relation_out: HashMap<String, Vec<usize>>,
    relation_in: HashMap<String, Vec<usize>>,
    semantics_by_collection: HashMap<String, Vec<usize>>,
    search_blobs: Vec<String>,
    dual_by_key: HashMap<String, String>,
    relation_index_version: Option<String>,
    semantic_index_version: Option<String>,
}

// ---------------------------------------------------------------------------
// 路径与加载
// ---------------------------------------------------------------------------

pub fn default_root() -> PathBuf {
    if let Ok(dir) = std::env::var("ALIOTH_EXCHANGE_ONTOLOGY_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    // Meta/backend/collection → Meta/backend → Meta → 仓库根
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = manifest.ancestors().nth(3) {
        if root.join(SNAPSHOT_REL).is_file() {
            return root.to_path_buf();
        }
    }
    // 兜底：从 CWD 上溯
    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors().take(8) {
            if ancestor.join(SNAPSHOT_REL).is_file() {
                return ancestor.to_path_buf();
            }
        }
    }
    PathBuf::from(".")
}

fn artifact_stamp(path: &Path) -> std::result::Result<ArtifactStamp, String> {
    let metadata = std::fs::metadata(path)
        .map_err(|e| format!("读取产物元数据失败（{}）: {e}", path.display()))?;
    let modified = metadata
        .modified()
        .map_err(|e| format!("读取产物 mtime 失败（{}）: {e}", path.display()))?;
    Ok(ArtifactStamp {
        path: path.to_path_buf(),
        modified,
        bytes: metadata.len(),
    })
}

pub fn load(root: &Path) -> std::result::Result<ExchangeOntology, String> {
    let snapshot_path = root.join(SNAPSHOT_REL);
    let relation_path = root.join(RELATION_INDEX_REL);
    let semantic_path = root.join(SEMANTIC_INDEX_REL);

    let stamps = vec![
        artifact_stamp(&snapshot_path)?,
        artifact_stamp(&relation_path)?,
        artifact_stamp(&semantic_path)?,
    ];
    let snapshot_text = std::fs::read_to_string(&snapshot_path)
        .map_err(|e| format!("读取交换快照失败（{}）: {e}", snapshot_path.display()))?;
    let relation_text = std::fs::read_to_string(&relation_path).map_err(|e| {
        format!(
            "读取 relation-index 失败（{}）: {e}",
            relation_path.display()
        )
    })?;
    let semantic_text = std::fs::read_to_string(&semantic_path).map_err(|e| {
        format!(
            "读取 semantic-index 失败（{}）: {e}",
            semantic_path.display()
        )
    })?;
    build(&snapshot_text, &relation_text, &semantic_text, stamps)
}

fn build(
    snapshot_text: &str,
    relation_text: &str,
    semantic_text: &str,
    stamps: Vec<ArtifactStamp>,
) -> std::result::Result<ExchangeOntology, String> {
    let snapshot: ModelSnapshot =
        serde_json::from_str(snapshot_text).map_err(|e| format!("解析交换快照失败: {e}"))?;
    snapshot
        .validate()
        .map_err(|report| format!("交换快照校验失败: {report:?}"))?;
    let relation_details = parse_relation_index(relation_text)?;
    let semantic_details = parse_semantic_index(semantic_text)?;

    let mut concept_index = HashMap::with_capacity(snapshot.concepts.len());
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut relation_out: HashMap<String, Vec<usize>> = HashMap::new();
    let mut relation_in: HashMap<String, Vec<usize>> = HashMap::new();
    let mut semantics_by_collection: HashMap<String, Vec<usize>> = HashMap::new();

    for (idx, concept) in snapshot.concepts.iter().enumerate() {
        concept_index.insert(concept.table.clone(), idx);
        for parent in &concept.parents {
            children
                .entry(parent.clone())
                .or_default()
                .push(concept.table.clone());
        }
    }
    for (idx, relation) in snapshot.relations.iter().enumerate() {
        relation_out
            .entry(relation.from.collection.clone())
            .or_default()
            .push(idx);
        relation_in
            .entry(relation.to.collection.clone())
            .or_default()
            .push(idx);
    }
    for (idx, semantic) in snapshot.semantics.iter().enumerate() {
        semantics_by_collection
            .entry(semantic.target.collection.clone())
            .or_default()
            .push(idx);
    }

    let lifecycle = lifecycle_set(&snapshot);

    let mut search_blobs = Vec::with_capacity(snapshot.concepts.len());
    for concept in &snapshot.concepts {
        let mut blob = String::new();
        blob.push_str(&concept.table);
        blob.push(' ');
        blob.push_str(&concept.name);
        for parent in &concept.parents {
            blob.push(' ');
            blob.push_str(parent);
        }
        for field in &concept.fields {
            blob.push(' ');
            blob.push_str(&field.name);
        }
        if let Some(indices) = semantics_by_collection.get(&concept.table) {
            for idx in indices {
                let semantic = &snapshot.semantics[*idx];
                blob.push(' ');
                blob.push_str(&semantic.term);
                if let Some(detail) = semantic_details.get(&(
                    semantic.target.collection.clone(),
                    semantic.target.field.clone().unwrap_or_default(),
                )) {
                    blob.push(' ');
                    blob.push_str(&detail.description);
                    for term in &detail.terms {
                        blob.push(' ');
                        blob.push_str(&term.name);
                        blob.push(' ');
                        blob.push_str(&term.definition);
                        for synonym in &term.synonyms {
                            blob.push(' ');
                            blob.push_str(synonym);
                        }
                    }
                    for value in &detail.enum_values {
                        blob.push(' ');
                        blob.push_str(&value.code);
                        blob.push(' ');
                        blob.push_str(&value.label);
                    }
                }
            }
        }
        search_blobs.push(blob.to_lowercase());
    }

    let dual_by_key = build_dual_index(&relation_details);
    let relation_index_version = index_version(relation_text);
    let semantic_index_version = index_version(semantic_text);

    Ok(ExchangeOntology {
        snapshot,
        stamps,
        relation_details,
        semantic_details,
        concept_index,
        children,
        lifecycle,
        relation_out,
        relation_in,
        semantics_by_collection,
        search_blobs,
        dual_by_key,
        relation_index_version,
        semantic_index_version,
    })
}

/// 产物头部 `# model_version: …`（缺失/空值为 None）。
fn index_version(text: &str) -> Option<String> {
    text.lines()
        .take_while(|line| line.starts_with('#'))
        .find_map(|line| {
            line.strip_prefix("# model_version:")
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
}

/// 解析编译期内嵌的三件产物（`embedded` feature）；用于无仓库源码树的部署面。
#[cfg(feature = "embedded")]
pub fn load_embedded() -> std::result::Result<ExchangeOntology, String> {
    build(
        EMBEDDED_SNAPSHOT,
        EMBEDDED_RELATION_INDEX,
        EMBEDDED_SEMANTIC_INDEX,
        Vec::new(),
    )
}

/// `.tmp/model-applied.json` 的版本（缺失/不可解析/空值 ⇒ None；文件不存在是正常态）。
pub fn applied_marker_version(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join(".tmp/model-applied.json")).ok()?;
    let doc: serde_json::Value = serde_json::from_str(&text).ok()?;
    doc.get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn version_components(value: &str) -> Vec<u64> {
    value
        .trim()
        .trim_start_matches('v')
        .split(|ch: char| !ch.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<u64>().ok())
        .collect()
}

pub fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    let left_parts = version_components(left);
    let right_parts = version_components(right);
    let max = left_parts.len().max(right_parts.len());
    for index in 0..max {
        let left_value = left_parts.get(index).copied().unwrap_or(0);
        let right_value = right_parts.get(index).copied().unwrap_or(0);
        match left_value.cmp(&right_value) {
            std::cmp::Ordering::Equal => continue,
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

/// 台账 `verified` 与 applied marker 取较新者（等值取台账），与
/// `scripts/lib/model-version.ts::pickAppliedModelVersion` 同语义。
pub fn pick_latest_version(
    ledger: Option<String>,
    applied: Option<String>,
) -> (Option<String>, Option<&'static str>) {
    match (ledger, applied) {
        (Some(ledger), Some(applied)) => {
            if compare_versions(&applied, &ledger) == std::cmp::Ordering::Greater {
                (Some(applied), Some("applied-marker"))
            } else {
                (Some(ledger), Some("ledger"))
            }
        }
        (Some(ledger), None) => (Some(ledger), Some("ledger")),
        (None, Some(applied)) => (Some(applied), Some("applied-marker")),
        (None, None) => (None, None),
    }
}

fn lifecycle_set(snapshot: &ModelSnapshot) -> HashSet<String> {
    let mut set: HashSet<String> = HashSet::new();
    set.insert("zc_id_lifecycle".to_string());
    let mut changed = true;
    while changed {
        changed = false;
        for concept in &snapshot.concepts {
            if set.contains(&concept.table) {
                continue;
            }
            if concept.parents.iter().any(|parent| set.contains(parent)) {
                set.insert(concept.table.clone());
                changed = true;
            }
        }
    }
    set
}

// ---------------------------------------------------------------------------
// TSV 解析
// ---------------------------------------------------------------------------

fn parse_relation_index(
    text: &str,
) -> std::result::Result<HashMap<String, RelationDetail>, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cells: Vec<&str> = line.split('\t').collect();
        if cells.first().copied() != Some("E") {
            continue;
        }
        if cells.len() != 13 {
            return Err(format!(
                "relation-index 列数非法：期望 13，实际 {}（行首 {}）",
                cells.len(),
                cells.get(1).copied().unwrap_or("<empty>")
            ));
        }
        let detail = RelationDetail {
            source: cells[1].to_string(),
            rel: cells[2].to_string(),
            card: cells[3].to_string(),
            kind: cells[4].to_string(),
            target: cells[5].to_string(),
            local_key: cells[6].to_string(),
            target_key: cells[7].to_string(),
            junction_table: cells[8].to_string(),
            junction_left_key: cells[9].to_string(),
            junction_right_key: cells[10].to_string(),
            local_array: cells[11].to_string(),
            data_type: cells[12].to_string(),
        };
        out.insert(format!("{}.{}", detail.source, detail.rel), detail);
    }
    Ok(out)
}

fn parse_semantic_index(
    text: &str,
) -> std::result::Result<HashMap<(String, String), SemanticDetail>, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cells: Vec<&str> = line.split('\t').collect();
        if cells.first().copied() != Some("S") {
            continue;
        }
        if cells.len() != 7 {
            return Err(format!(
                "semantic-index 列数非法：期望 7，实际 {}（行首 {}）",
                cells.len(),
                cells.get(1).copied().unwrap_or("<empty>")
            ));
        }
        let collection = cells[1].to_string();
        let field = cells[2].to_string();
        let description = unescape_index_text(cells[3]);
        let terms = parse_terms(&unescape_index_text(cells[5]));
        let enum_values = parse_enum_values(&unescape_index_text(cells[6]));
        out.insert(
            (collection.clone(), field.clone()),
            SemanticDetail {
                description,
                source_level: cells[4].to_string(),
                terms,
                enum_values,
            },
        );
    }
    Ok(out)
}

/// 与 `scripts/generate-exchange-model-snapshot.ts` / `crud/build.rs` 同表：
/// `\\ \t \n \r \x1F \x1E \x1D`。
fn unescape_index_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('x') => {
                let hi = chars.next();
                let lo = chars.next();
                match (
                    hi.and_then(|c| c.to_digit(16)),
                    lo.and_then(|c| c.to_digit(16)),
                ) {
                    (Some(hi), Some(lo)) => {
                        let code = hi * 16 + lo;
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    _ => {
                        out.push('\\');
                        out.push('x');
                        if let Some(hi) = hi {
                            out.push(hi);
                        }
                        if let Some(lo) = lo {
                            out.push(lo);
                        }
                    }
                }
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn parse_terms(value: &str) -> Vec<TermView> {
    value
        .split('\u{1f}')
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let mut parts = entry.split('\u{1e}');
            let name = parts.next().unwrap_or_default().to_string();
            let definition = parts.next().unwrap_or_default().to_string();
            let synonyms = parts
                .next()
                .unwrap_or_default()
                .split('\u{1d}')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            TermView {
                name,
                definition,
                synonyms,
            }
        })
        .collect()
}

fn parse_enum_values(value: &str) -> Vec<EnumValueView> {
    value
        .split('\u{1e}')
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let mut parts = entry.split('\u{1d}');
            let code = parts.next().unwrap_or_default().to_string();
            let label = parts.next().unwrap_or(&code).to_string();
            EnumValueView { code, label }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 关系判定
// ---------------------------------------------------------------------------

fn build_dual_index(details: &HashMap<String, RelationDetail>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (key, detail) in details {
        let Some(junction) = detail.junction() else {
            continue;
        };
        if detail.mechanism() == "fk" {
            continue;
        }
        let mirror_key = format!("{}.{}", detail.target, detail.source);
        let Some(mirror) = details.get(&mirror_key) else {
            continue;
        };
        let Some(mirror_junction) = mirror.junction() else {
            continue;
        };
        if mirror_junction != junction {
            continue;
        }
        if mirror.junction_left() == detail.junction_right()
            && mirror.junction_right() == detail.junction_left()
            && mirror.target == detail.source
            && mirror.source == detail.target
        {
            out.insert(key.clone(), mirror_key.clone());
            out.insert(mirror_key, key.clone());
        }
    }
    out
}

fn quote_ident(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

struct DecisionParts {
    predicate: String,
    sql: String,
    structural_holds: Option<bool>,
    note: String,
}

fn decide_parts(
    detail: &RelationDetail,
    left_value: Option<&str>,
    right_value: Option<&str>,
) -> DecisionParts {
    let source = quote_ident(&detail.source);
    let target = quote_ident(&detail.target);
    let local_key = quote_ident(detail.local_key_or_id());
    let target_key = quote_ident(detail.target_key_or_id());
    match detail.mechanism() {
        "fk" => {
            let predicate = format!("{source}.{local_key} = {target}.{target_key}");
            let holds = match (left_value, right_value) {
                (Some(left), Some(right)) => Some(left.trim() == right.trim()),
                _ => None,
            };
            DecisionParts {
                predicate,
                sql: "SELECT ($1::text = $2::text) AS holds".to_string(),
                structural_holds: holds,
                note: "fk：参数按左键值、右键值绑定；结构判定仅比较两个键值是否相等。".to_string(),
            }
        }
        "rr" => {
            let junction = quote_ident(detail.junction().unwrap_or("<junction>"));
            let left_key = quote_ident(detail.junction_right());
            let right_key = quote_ident(detail.junction_left());
            let predicate = format!(
                "EXISTS (SELECT 1 FROM {junction} AS j WHERE j.{left_key} = {source}.{local_key} AND j.{right_key} = {target}.{target_key})"
            );
            let sql = format!(
                "SELECT EXISTS (SELECT 1 FROM {junction} AS j WHERE j.{left_key} = $1 AND j.{right_key} = $2) AS holds"
            );
            DecisionParts {
                predicate,
                sql,
                structural_holds: None,
                note: "rr：反向 junction；参数按源行 id、目标行 id 绑定，真实存在性由数据面执行 SQL 判定。"
                    .to_string(),
            }
        }
        _ => {
            let junction = quote_ident(detail.junction().unwrap_or("<junction>"));
            let left_key = quote_ident(detail.junction_left());
            let right_key = quote_ident(detail.junction_right());
            let predicate = format!(
                "EXISTS (SELECT 1 FROM {junction} AS j WHERE j.{left_key} = {source}.{local_key} AND j.{right_key} = {target}.{target_key})"
            );
            let sql = format!(
                "SELECT EXISTS (SELECT 1 FROM {junction} AS j WHERE j.{left_key} = $1 AND j.{right_key} = $2) AS holds"
            );
            DecisionParts {
                predicate,
                sql,
                structural_holds: None,
                note: "r：junction 关系；参数按源行 id、目标行 id 绑定，真实存在性由数据面执行 SQL 判定。"
                    .to_string(),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 响应模型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct TermView {
    pub name: String,
    pub definition: String,
    pub synonyms: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnumValueView {
    pub code: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RelationView {
    pub name: String,
    pub source: String,
    pub relation: String,
    pub target: String,
    pub mechanism: String,
    pub card: String,
    pub junction_table: Option<String>,
    pub local_key: String,
    pub target_key: String,
    pub junction_left_key: Option<String>,
    pub junction_right_key: Option<String>,
    pub data_type: Option<String>,
    pub dual: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConceptSummary {
    pub table: String,
    pub parents: usize,
    pub fields: usize,
    pub relations_out: usize,
    pub relations_in: usize,
    pub lifecycle: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConceptDetail {
    pub table: String,
    pub parents: Vec<String>,
    pub children: Vec<String>,
    pub fields: Vec<FieldView>,
    pub relations_out: Vec<RelationView>,
    pub relations_in: Vec<RelationView>,
    pub semantics: Vec<SemanticView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FieldView {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SemanticView {
    pub collection: String,
    pub field: String,
    pub term: String,
    pub description: String,
    pub source_level: String,
    pub terms: Vec<TermView>,
    pub enum_values: Vec<EnumValueView>,
}

#[derive(Debug, Serialize)]
pub struct Page<T> {
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub items: Vec<T>,
}

#[derive(Debug, Serialize)]
pub struct MechanismCounts {
    pub fk: usize,
    pub r: usize,
    pub rr: usize,
}

#[derive(Debug, Serialize)]
pub struct ArtifactView {
    pub path: String,
    pub modified: String,
    pub bytes: u64,
}

#[derive(Debug, Serialize)]
pub struct FreshnessView {
    /// 台账 `verified` 最新版本与 applied marker 取较新者（与 `scripts/lib/model-version.ts` 同语义）。
    pub latest_published: Option<String>,
    pub ledger_version: Option<String>,
    pub applied_marker: Option<String>,
    /// `ledger` 或 `applied-marker`。
    pub source: Option<String>,
    pub status: String,
    pub note: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MetaView {
    pub contract_version: String,
    pub model_version: String,
    pub package_id: String,
    pub producer: String,
    pub counts: Counts,
    pub mechanisms: MechanismCounts,
    pub lifecycle_relations: usize,
    pub junction_relations: usize,
    pub dimensions: Vec<String>,
    pub artifacts: Vec<ArtifactView>,
    pub freshness: FreshnessView,
}

#[derive(Debug, Serialize)]
pub struct Counts {
    pub concepts: usize,
    pub relations: usize,
    pub semantics: usize,
    pub dimensions: usize,
}

#[derive(Debug, Deserialize)]
pub struct ConceptQuery {
    pub q: Option<String>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct RelationQuery {
    pub q: Option<String>,
    pub source: Option<String>,
    pub target: Option<String>,
    pub mechanism: Option<String>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct SemanticQuery {
    pub q: Option<String>,
    pub collection: Option<String>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct DecideRequest {
    pub source: String,
    pub relation: String,
    pub left_key_value: Option<String>,
    pub right_key_value: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DecideResponse {
    pub found: bool,
    pub relation: Option<RelationView>,
    pub predicate: Option<String>,
    pub sql: Option<String>,
    pub structural_holds: Option<bool>,
    pub note: Option<String>,
}

// ---------------------------------------------------------------------------
// 视图构造
// ---------------------------------------------------------------------------

impl ExchangeOntology {
    pub fn relation_view(&self, idx: usize) -> RelationView {
        let relation = &self.snapshot.relations[idx];
        let detail = self.relation_details.get(&relation.name);
        let source = relation.from.collection.clone();
        let relation_short = relation
            .name
            .strip_prefix(&format!("{source}."))
            .unwrap_or(&relation.name)
            .to_string();
        let mechanism = detail
            .map(RelationDetail::mechanism)
            .unwrap_or_else(|| match relation.mechanism {
                runtime_contract::exchange::RelationMechanism::Fk => "fk",
                runtime_contract::exchange::RelationMechanism::R => "r",
                runtime_contract::exchange::RelationMechanism::Rr => "rr",
            })
            .to_string();
        RelationView {
            name: relation.name.clone(),
            source,
            relation: relation_short,
            target: relation.to.collection.clone(),
            mechanism,
            card: detail.map(|d| d.card.clone()).unwrap_or_default(),
            junction_table: detail
                .and_then(RelationDetail::junction)
                .map(str::to_string),
            local_key: detail
                .map(|d| d.local_key_or_id().to_string())
                .unwrap_or_else(|| "id".to_string()),
            target_key: detail
                .map(|d| d.target_key_or_id().to_string())
                .unwrap_or_else(|| "id".to_string()),
            junction_left_key: detail
                .and_then(|d| non_dash(&d.junction_left_key))
                .map(str::to_string),
            junction_right_key: detail
                .and_then(|d| non_dash(&d.junction_right_key))
                .map(str::to_string),
            data_type: detail
                .and_then(RelationDetail::data_type)
                .map(str::to_string),
            dual: self.dual_by_key.get(&relation.name).cloned(),
        }
    }

    pub fn semantic_view(&self, idx: usize) -> SemanticView {
        let semantic = &self.snapshot.semantics[idx];
        let field = semantic.target.field.clone().unwrap_or_default();
        let detail = self
            .semantic_details
            .get(&(semantic.target.collection.clone(), field.clone()));
        SemanticView {
            collection: semantic.target.collection.clone(),
            field,
            term: semantic.term.clone(),
            description: detail.map(|d| d.description.clone()).unwrap_or_default(),
            source_level: detail.map(|d| d.source_level.clone()).unwrap_or_default(),
            terms: detail.map(|d| d.terms.clone()).unwrap_or_default(),
            enum_values: detail.map(|d| d.enum_values.clone()).unwrap_or_default(),
        }
    }

    pub fn concept_summary(&self, idx: usize) -> ConceptSummary {
        let concept = &self.snapshot.concepts[idx];
        ConceptSummary {
            table: concept.table.clone(),
            parents: concept.parents.len(),
            fields: concept.fields.len(),
            relations_out: self
                .relation_out
                .get(&concept.table)
                .map(Vec::len)
                .unwrap_or(0),
            relations_in: self
                .relation_in
                .get(&concept.table)
                .map(Vec::len)
                .unwrap_or(0),
            lifecycle: self.lifecycle.contains(&concept.table),
        }
    }

    pub fn concept_detail(&self, table: &str) -> Option<ConceptDetail> {
        let idx = *self.concept_index.get(table)?;
        let concept = &self.snapshot.concepts[idx];
        let relations_out = self
            .relation_out
            .get(table)
            .map(|indices| indices.iter().map(|i| self.relation_view(*i)).collect())
            .unwrap_or_default();
        let relations_in = self
            .relation_in
            .get(table)
            .map(|indices| indices.iter().map(|i| self.relation_view(*i)).collect())
            .unwrap_or_default();
        let semantics = self
            .semantics_by_collection
            .get(table)
            .map(|indices| indices.iter().map(|i| self.semantic_view(*i)).collect())
            .unwrap_or_default();
        Some(ConceptDetail {
            table: concept.table.clone(),
            parents: concept.parents.clone(),
            children: self.children.get(table).cloned().unwrap_or_default(),
            fields: concept
                .fields
                .iter()
                .map(|field| FieldView {
                    name: field.name.clone(),
                    data_type: field.data_type.clone(),
                    nullable: field.nullable,
                })
                .collect(),
            relations_out,
            relations_in,
            semantics,
        })
    }
}

// ---------------------------------------------------------------------------
// Public read API / cache
// ---------------------------------------------------------------------------

fn page_bounds(offset: Option<usize>, limit: Option<usize>) -> (usize, usize) {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    (offset, limit)
}

fn matches(haystack: &str, needle: &str) -> bool {
    needle.is_empty() || haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// 三件静态产物的当前 mtime/大小（供缓存失效判定）。
pub fn artifact_stamps(root: &Path) -> std::result::Result<Vec<ArtifactStamp>, String> {
    Ok(vec![
        artifact_stamp(&root.join(SNAPSHOT_REL))?,
        artifact_stamp(&root.join(RELATION_INDEX_REL))?,
        artifact_stamp(&root.join(SEMANTIC_INDEX_REL))?,
    ])
}

impl ExchangeOntology {
    /// 从仓库根加载；调用方也可用 [`default_root`] 解析本仓根。
    pub fn load(root: &Path) -> std::result::Result<Self, String> {
        self::load(root)
    }

    /// 从编译期内嵌产物加载（`embedded` feature）。
    #[cfg(feature = "embedded")]
    pub fn load_embedded() -> std::result::Result<Self, String> {
        self::load_embedded()
    }

    pub fn stamps(&self) -> &[ArtifactStamp] {
        &self.stamps
    }

    pub fn snapshot(&self) -> &ModelSnapshot {
        &self.snapshot
    }

    pub fn dimension_names(&self) -> Vec<String> {
        self.snapshot
            .dimensions
            .iter()
            .map(|axis| match axis {
                CoordinateAxis::Scene => "scene".to_string(),
                CoordinateAxis::Factor => "factor".to_string(),
                CoordinateAxis::Function => "function".to_string(),
            })
            .collect()
    }

    pub fn counts(&self) -> Counts {
        Counts {
            concepts: self.snapshot.concepts.len(),
            relations: self.snapshot.relations.len(),
            semantics: self.snapshot.semantics.len(),
            dimensions: self.snapshot.dimensions.len(),
        }
    }

    pub fn mechanism_counts(&self) -> MechanismCounts {
        let mut counts = MechanismCounts { fk: 0, r: 0, rr: 0 };
        for detail in self.relation_details.values() {
            match detail.mechanism() {
                "fk" => counts.fk += 1,
                "rr" => counts.rr += 1,
                _ => counts.r += 1,
            }
        }
        counts
    }

    pub fn lifecycle_relation_count(&self) -> usize {
        self.relation_details
            .values()
            .filter(|detail| {
                let junction = detail.junction().unwrap_or_default();
                junction.starts_with("zc_id_lifecycle_r_")
                    || detail.target.starts_with("zc_id_stus")
            })
            .count()
    }

    pub fn junction_relation_count(&self) -> usize {
        self.relation_details
            .values()
            .filter(|detail| detail.junction().is_some())
            .count()
    }

    pub fn concept_page(
        &self,
        q: &str,
        offset: usize,
        limit: usize,
    ) -> (usize, Vec<ConceptSummary>) {
        let (offset, limit) = page_bounds(Some(offset), Some(limit));
        let filtered: Vec<usize> = (0..self.snapshot.concepts.len())
            .filter(|idx| matches(&self.search_blobs[*idx], q))
            .collect();
        let total = filtered.len();
        let items = filtered
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|idx| self.concept_summary(idx))
            .collect();
        (total, items)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn relation_page(
        &self,
        q: &str,
        source: &str,
        target: &str,
        mechanism: &str,
        offset: usize,
        limit: usize,
    ) -> (usize, Vec<RelationView>) {
        let (offset, limit) = page_bounds(Some(offset), Some(limit));
        let needle_lower = q.to_lowercase();
        let mut filtered: Vec<usize> = Vec::new();
        for idx in 0..self.snapshot.relations.len() {
            let relation = &self.snapshot.relations[idx];
            let detail = self.relation_details.get(&relation.name);
            if !source.is_empty() && relation.from.collection != source {
                continue;
            }
            if !target.is_empty() && relation.to.collection != target {
                continue;
            }
            let relation_mechanism =
                detail
                    .map(RelationDetail::mechanism)
                    .unwrap_or(match relation.mechanism {
                        runtime_contract::exchange::RelationMechanism::Fk => "fk",
                        runtime_contract::exchange::RelationMechanism::R => "r",
                        runtime_contract::exchange::RelationMechanism::Rr => "rr",
                    });
            if !mechanism.is_empty() && relation_mechanism != mechanism {
                continue;
            }
            if !needle_lower.is_empty() {
                let haystack = format!(
                    "{} {} {} {} {} {}",
                    relation.name,
                    relation.from.collection,
                    relation.to.collection,
                    detail.map(|d| d.card.as_str()).unwrap_or_default(),
                    relation_mechanism,
                    detail
                        .and_then(RelationDetail::junction)
                        .unwrap_or_default()
                );
                if !haystack.to_lowercase().contains(&needle_lower) {
                    continue;
                }
            }
            filtered.push(idx);
        }
        let total = filtered.len();
        let items = filtered
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|idx| self.relation_view(idx))
            .collect();
        (total, items)
    }

    pub fn semantic_page(
        &self,
        q: &str,
        collection: &str,
        offset: usize,
        limit: usize,
    ) -> (usize, Vec<SemanticView>) {
        let (offset, limit) = page_bounds(Some(offset), Some(limit));
        let mut filtered: Vec<usize> = Vec::new();
        for idx in 0..self.snapshot.semantics.len() {
            if !collection.is_empty()
                && self.snapshot.semantics[idx].target.collection != collection
            {
                continue;
            }
            let view = self.semantic_view(idx);
            let haystack = format!(
                "{} {} {} {} {}",
                view.collection,
                view.field,
                view.term,
                view.description,
                view.terms
                    .iter()
                    .map(|term| format!(
                        "{} {} {}",
                        term.name,
                        term.definition,
                        term.synonyms.join(" ")
                    ))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            if matches(&haystack, q) {
                filtered.push(idx);
            }
        }
        let total = filtered.len();
        let items = filtered
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|idx| self.semantic_view(idx))
            .collect();
        (total, items)
    }

    pub fn decide_result(
        &self,
        source: &str,
        relation: &str,
        left_key_value: Option<&str>,
        right_key_value: Option<&str>,
    ) -> DecideResponse {
        let source = source.trim();
        let relation_input = relation.trim();
        if source.is_empty() || relation_input.is_empty() {
            return DecideResponse {
                found: false,
                relation: None,
                predicate: None,
                sql: None,
                structural_holds: None,
                note: Some("source 与 relation 均不能为空".to_string()),
            };
        }
        let relation_short = relation_input
            .strip_prefix(&format!("{source}."))
            .unwrap_or(relation_input);
        let key = format!("{source}.{relation_short}");
        let Some(detail) = self.relation_details.get(&key) else {
            return DecideResponse {
                found: false,
                relation: None,
                predicate: None,
                sql: None,
                structural_holds: None,
                note: Some(format!(
                    "未在交换本体中找到关系 {key}（source={source}, relation={relation_short}）"
                )),
            };
        };
        let Some(idx) = self
            .snapshot
            .relations
            .iter()
            .position(|relation| relation.name == key)
        else {
            return DecideResponse {
                found: false,
                relation: None,
                predicate: None,
                sql: None,
                structural_holds: None,
                note: Some(format!(
                    "未在交换本体中找到关系 {key}（source={source}, relation={relation_short}）"
                )),
            };
        };
        let parts = decide_parts(detail, left_key_value, right_key_value);
        DecideResponse {
            found: true,
            relation: Some(self.relation_view(idx)),
            predicate: Some(parts.predicate),
            sql: Some(parts.sql),
            structural_holds: parts.structural_holds,
            note: Some(parts.note),
        }
    }
}

/// Agent 工具的统一入参 schema（AppAgent / EmpAgent 共用；CLI 不走此 schema）。
pub fn query_parameters_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["concepts", "concept", "relations", "semantics", "decide"],
                "description": "查询类型；缺省 concepts"
            },
            "q": { "type": "string", "description": "关键词（概念/关系/术语/隐性语义搜索；语义含同义词）" },
            "table": { "type": "string", "description": "概念表名（action=concept 必填）" },
            "source": { "type": "string", "description": "关系源表（action=relations 过滤 / decide 必填）" },
            "relation": { "type": "string", "description": "关系名（action=decide 必填；可带 source. 前缀）" },
            "mechanism": { "type": "string", "enum": ["fk", "r", "rr"], "description": "关系机制过滤（action=relations）" },
            "collection": { "type": "string", "description": "语义目标集合过滤（action=semantics）" },
            "left_key_value": { "type": "string", "description": "decide：左键值（fk 可判）" },
            "right_key_value": { "type": "string", "description": "decide：右键值（fk 可判）" },
            "limit": { "type": "integer", "description": "条数上限（默认 20，硬上限 100）" }
        },
        "additionalProperties": false
    })
}

fn query_limit(params: &serde_json::Value) -> usize {
    match params.get("limit").and_then(serde_json::Value::as_i64) {
        Some(value) if value > 0 => (value as usize).min(MAX_QUERY_LIMIT),
        _ => DEFAULT_QUERY_LIMIT,
    }
}

fn query_str<'a>(params: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

impl ExchangeOntology {
    /// 两个 Agent 工具共用的查询入口；`params` 形状 = [`query_parameters_schema`]。
    ///
    /// 输出统一携带 `provenance`（contract/model/package）——调用方可发现产物漂移。
    pub fn query(
        &self,
        params: &serde_json::Value,
    ) -> std::result::Result<serde_json::Value, String> {
        let action = query_str(params, "action").unwrap_or("concepts");
        let limit = query_limit(params);
        let snapshot = self.snapshot();
        let provenance = serde_json::json!({
            "contract_version": snapshot.contract_version,
            "model_version": snapshot.model_version,
            "package_id": snapshot.package_id,
        });

        let payload = match action {
            "concepts" => {
                let q = query_str(params, "q").unwrap_or_default();
                let (total, items) = self.concept_page(q, 0, limit);
                serde_json::json!({
                    "action": "concepts",
                    "total": total,
                    "limit": limit,
                    "items": items,
                })
            }
            "concept" => {
                let Some(table) = query_str(params, "table") else {
                    return Err("action=concept 缺少参数 `table`".to_string());
                };
                let Some(mut detail) = self.concept_detail(table) else {
                    return Err(format!("概念不存在: {table}"));
                };
                let out_total = detail.relations_out.len();
                let in_total = detail.relations_in.len();
                let sem_total = detail.semantics.len();
                detail.relations_out.truncate(limit);
                detail.relations_in.truncate(limit);
                detail.semantics.truncate(limit);
                serde_json::json!({
                    "action": "concept",
                    "table": detail.table,
                    "parents": detail.parents,
                    "children": detail.children,
                    "fields": detail.fields,
                    "relations_out": detail.relations_out,
                    "relations_in": detail.relations_in,
                    "semantics": detail.semantics,
                    "truncated": {
                        "relations_out": out_total > limit,
                        "relations_in": in_total > limit,
                        "semantics": sem_total > limit,
                    },
                })
            }
            "relations" => {
                let q = query_str(params, "q").unwrap_or_default();
                let source = query_str(params, "source").unwrap_or_default();
                let mechanism = query_str(params, "mechanism").unwrap_or_default();
                let (total, items) = self.relation_page(q, source, "", mechanism, 0, limit);
                serde_json::json!({
                    "action": "relations",
                    "total": total,
                    "limit": limit,
                    "items": items,
                })
            }
            "semantics" => {
                let q = query_str(params, "q").unwrap_or_default();
                let collection = query_str(params, "collection").unwrap_or_default();
                let (total, items) = self.semantic_page(q, collection, 0, limit);
                serde_json::json!({
                    "action": "semantics",
                    "total": total,
                    "limit": limit,
                    "items": items,
                })
            }
            "decide" => {
                let Some(source) = query_str(params, "source") else {
                    return Err("action=decide 缺少参数 `source`".to_string());
                };
                let Some(relation) = query_str(params, "relation") else {
                    return Err("action=decide 缺少参数 `relation`".to_string());
                };
                let decision = self.decide_result(
                    source,
                    relation,
                    query_str(params, "left_key_value"),
                    query_str(params, "right_key_value"),
                );
                serde_json::json!({
                    "action": "decide",
                    "source": source,
                    "relation": relation,
                    "decision": decision,
                })
            }
            other => {
                return Err(format!(
                    "未知 action: '{other}'（允许 concepts/concept/relations/semantics/decide）"
                ))
            }
        };

        let mut output = payload;
        if let serde_json::Value::Object(map) = &mut output {
            map.insert("provenance".to_string(), provenance);
        }
        Ok(output)
    }
}

/// mtime 失效缓存：模型发布刷新三件产物后，下一次 `get` 自动重载。
pub struct CachedOntology {
    inner: RwLock<Option<Arc<ExchangeOntology>>>,
}

impl CachedOntology {
    pub const fn new() -> Self {
        Self {
            inner: RwLock::new(None),
        }
    }

    pub fn get(&self) -> std::result::Result<Arc<ExchangeOntology>, String> {
        self.get_from(&default_root())
    }

    pub fn get_from(&self, root: &Path) -> std::result::Result<Arc<ExchangeOntology>, String> {
        let current = artifact_stamps(root)?;
        if let Ok(guard) = self.inner.read() {
            if let Some(cache) = guard.as_ref() {
                if cache.stamps == current {
                    return Ok(Arc::clone(cache));
                }
            }
        }
        let fresh = Arc::new(ExchangeOntology::load(root)?);
        if let Ok(mut guard) = self.inner.write() {
            *guard = Some(Arc::clone(&fresh));
        }
        Ok(fresh)
    }
}

impl CachedOntology {
    /// 优先读仓库静态产物；运行时不存在时回退到编译期内嵌产物。
    #[cfg(feature = "embedded")]
    pub fn get_or_embedded(&self) -> std::result::Result<Arc<ExchangeOntology>, String> {
        match self.get() {
            Ok(cache) => Ok(cache),
            Err(runtime_error) => {
                if let Ok(guard) = self.inner.read() {
                    if let Some(cache) = guard.as_ref() {
                        if cache.stamps.is_empty() {
                            return Ok(Arc::clone(cache));
                        }
                    }
                }
                let fresh = Arc::new(ExchangeOntology::load_embedded().map_err(|embedded_error| {
                format!("运行时产物不可用（{runtime_error}）；内嵌产物也不可用（{embedded_error}）")
            })?);
                if let Ok(mut guard) = self.inner.write() {
                    *guard = Some(Arc::clone(&fresh));
                }
                Ok(fresh)
            }
        }
    }
}

impl Default for CachedOntology {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn implicit_factor_transformation_semantics_are_searchable() {
        let ontology = ExchangeOntology::load(&default_root()).expect("load");
        let (total, items) = ontology.semantic_page("五要素互化", "", 0, 10);
        assert_eq!(total, 2, "同义词 MUST 命中两个要素转化锚点");
        assert!(items.iter().any(|item| {
            item.collection == "zc_id_cons-factor-cate" && item.field == "a_type_"
        }));
        assert!(items
            .iter()
            .any(|item| { item.collection == "zc_id_lifecycle" && item.field == "ak_source" }));
        assert!(items.iter().all(|item| item.description.contains("转化")));

        let (source_total, sources) = ontology.semantic_page("ak_source", "zc_id_lifecycle", 0, 10);
        assert_eq!(source_total, 1);
        assert!(sources[0].description.contains("时序"));
        assert!(sources[0].description.contains("前因"));

        let detail = ontology
            .concept_detail("zc_id_lifecycle")
            .expect("lifecycle concept");
        assert!(detail.semantics.iter().any(|semantic| {
            semantic.field == "ak_source" && semantic.description.contains("前因")
        }));
    }

    #[test]
    fn exchange_definition_and_space_semantics_are_searchable() {
        let ontology = ExchangeOntology::load(&default_root()).expect("load");
        let (definition_total, definitions) =
            ontology.semantic_page("交换总定义", "zc_id_cons-factor-cate", 0, 10);
        assert_eq!(definition_total, 1);
        assert!(definitions[0].terms.iter().any(|term| {
            term.name == "交换总定义"
                && term.definition.contains("参与交换")
                && term.definition.contains("同时为参与方可见")
        }));

        let (space_total, spaces) =
            ontology.semantic_page("数据空间", "zc_id_cons-factor-cate", 0, 10);
        assert_eq!(space_total, 1);
        let space = spaces[0]
            .terms
            .iter()
            .find(|term| term.name == "空间")
            .expect("空间术语");
        assert!(space.definition.contains("地理空间"));
        assert!(space.definition.contains("数据空间"));
        assert!(space.definition.contains("信息渠道"));
        assert!(space.synonyms.iter().any(|synonym| synonym == "信息渠道"));
    }

    use super::*;

    const REL: &str = "\
# header
E\tzc_id_agreement\tstatus\tToMany\tJunction\tzc_id_status\t-\t-\tzc_id_lifecycle_r_status\tref_left\tref_right\t-\tm2n
E\tzc_id_order\tcustomer\tToOne\tForward\tzc_id_entity\tfk_customer\tid\t-\t-\t-\t-\tm2o
E\tzc_id_entity\torders\tToMany\tReverse\tzc_id_order\tid\tfk_customer\t-\t-\t-\t-\thm
";

    #[test]
    fn parses_relation_index_with_structure() {
        let map = parse_relation_index(REL).expect("parse");
        let status = map.get("zc_id_agreement.status").expect("status");
        assert_eq!(status.mechanism(), "r");
        assert_eq!(status.junction(), Some("zc_id_lifecycle_r_status"));
        assert_eq!(status.junction_left(), "ref_left");
        assert_eq!(status.card, "ToMany");

        let customer = map.get("zc_id_order.customer").expect("customer");
        assert_eq!(customer.mechanism(), "fk");
        assert_eq!(customer.local_key_or_id(), "fk_customer");
        assert_eq!(customer.target_key_or_id(), "id");
    }

    #[test]
    fn fk_decision_compares_key_values() {
        let detail = RelationDetail {
            source: "zc_id_order".into(),
            rel: "customer".into(),
            card: "ToOne".into(),
            kind: "Forward".into(),
            target: "zc_id_entity".into(),
            local_key: "fk_customer".into(),
            target_key: "id".into(),
            junction_table: "-".into(),
            junction_left_key: "-".into(),
            junction_right_key: "-".into(),
            local_array: "-".into(),
            data_type: "m2o".into(),
        };
        let parts = decide_parts(&detail, Some("42"), Some("42"));
        assert_eq!(parts.structural_holds, Some(true));
        assert!(parts.predicate.contains("\"zc_id_order\".\"fk_customer\""));
        let parts = decide_parts(&detail, Some("42"), Some("43"));
        assert_eq!(parts.structural_holds, Some(false));
    }

    #[test]
    fn junction_decision_generates_exists_sql() {
        let detail = RelationDetail {
            source: "zc_id_agreement".into(),
            rel: "status".into(),
            card: "ToMany".into(),
            kind: "Junction".into(),
            target: "zc_id_status".into(),
            local_key: "-".into(),
            target_key: "-".into(),
            junction_table: "zc_id_lifecycle_r_status".into(),
            junction_left_key: "ref_left".into(),
            junction_right_key: "ref_right".into(),
            local_array: "-".into(),
            data_type: "m2n".into(),
        };
        let parts = decide_parts(&detail, None, None);
        assert!(parts.sql.starts_with("SELECT EXISTS"));
        assert!(parts.sql.contains("zc_id_lifecycle_r_status"));
        assert!(parts.sql.contains("$1"));
        assert_eq!(parts.structural_holds, None);
        assert!(parts.predicate.contains("EXISTS"));
    }

    #[test]
    fn semantic_terms_and_enums_roundtrip() {
        let terms = parse_terms("name\u{1e}definition\u{1e}s1\u{1d}s2");
        assert_eq!(terms.len(), 1);
        assert_eq!(terms[0].name, "name");
        assert_eq!(terms[0].synonyms, vec!["s1", "s2"]);
        let enums = parse_enum_values("A\u{1d}Label A\u{1e}B");
        assert_eq!(enums.len(), 2);
        assert_eq!(enums[0].label, "Label A");
        assert_eq!(enums[1].label, "B");
    }

    #[test]
    fn unescape_restores_control_separators() {
        assert_eq!(unescape_index_text("a\\x1Fb"), "a\u{1f}b");
        assert_eq!(unescape_index_text("a\\tb"), "a\tb");
        assert_eq!(unescape_index_text("a\\\\b"), "a\\b");
    }

    #[test]
    fn loads_repository_artifacts() {
        let cache = ExchangeOntology::load(&default_root())
            .expect("committed exchange artifacts must load");
        assert!(cache.snapshot.concepts.len() > 1000, "concept count");
        assert!(cache.snapshot.relations.len() > 1000, "relation count");
        assert!(
            cache.relation_details.len() > 1000,
            "relation-index detail count"
        );
        assert!(!cache.snapshot.model_version.is_empty());
        assert!(!cache.snapshot.package_id.is_empty());
        assert!(!cache.semantic_details.is_empty(), "semantic detail count");
    }

    #[cfg(feature = "embedded")]
    #[test]
    fn loads_embedded_artifacts() {
        let cache = ExchangeOntology::load_embedded().expect("embedded artifacts must parse");
        assert!(cache.snapshot.concepts.len() > 1000);
        assert!(cache.stamps.is_empty());
    }

    #[test]
    fn picks_newer_of_ledger_and_applied_marker() {
        let (version, source) =
            pick_latest_version(Some("v10.1.14".to_string()), Some("v10.1.21".to_string()));
        assert_eq!(version.as_deref(), Some("v10.1.21"));
        assert_eq!(source, Some("applied-marker"));

        let (version, source) =
            pick_latest_version(Some("v10.1.21".to_string()), Some("v10.1.20".to_string()));
        assert_eq!(version.as_deref(), Some("v10.1.21"));
        assert_eq!(source, Some("ledger"));

        assert_eq!(pick_latest_version(None, None), (None, None));
    }

    #[test]
    fn compares_numeric_version_segments() {
        assert_eq!(
            compare_versions("v10.1.21", "v10.1.9"),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            compare_versions("v10.1.21", "v10.1.21"),
            std::cmp::Ordering::Equal
        );
        assert_eq!(
            compare_versions("v9.9.9", "v10.0.0"),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn page_bounds_clamps_limit() {
        assert_eq!(page_bounds(None, None), (0, 50));
        assert_eq!(page_bounds(Some(10), Some(0)), (10, 1));
        assert_eq!(page_bounds(Some(10), Some(10_000)), (10, 500));
    }
}
