//! 发布本体图投影：snapshot / relation-index / semantic-index → `GraphProjection`。
//!
//! 来源围栏：本文件只读 [`ExchangeOntology`] 已解析的三件静态产物，不访问
//! `isahl_meta`、DB 或 live 声明面。图事实规则：
//! - 节点/边只由声明构造；不按表名前缀推域、不按术语文本合并、不生成共享术语边；
//! - 关系节点是 mechanism/card/junction/左右键/对偶声明的唯一权威，`reference` 边只
//!   携带 `reference_kind/storage/physical_key/target_table`；
//! - 语义绑定只取 snapshot 的 approved+effective 条目；semantic-index 中未与
//!   snapshot binding 对齐的行（pending/reviewed/rejected）不进入图；
//! - 坐标轴只有 scene/factor/function 三轴；status 是关系，不是第四轴；
//! - 所有输出边两端都在本次返回的节点集内；预算截断只产生 `next_cursor`。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use runtime_contract::exchange::{
    edge_budget_order, CoordinateAxis, GraphCollectionNode, GraphCoordinateAxisNode,
    GraphDerivation, GraphEdge, GraphEdgeKind, GraphEnumValueNode, GraphFieldNode, GraphFreshness,
    GraphLens, GraphMode, GraphNode, GraphPage, GraphProjection, GraphQuery, GraphReference,
    GraphRelationNode, GraphSeedKind, GraphSemanticBinding, GraphSemanticTermNode,
    GraphSourcePlane, GraphSourceRef, GraphSourceVersions, GraphStorage, GraphUnresolvedNode,
    ModelSnapshot, SnapshotConcept, CONTRACT_VERSION,
};

use crate::ExchangeOntology;

const DEFAULT_NODE_LIMIT: usize = 80;
const MAX_NODE_LIMIT: usize = 100;
const EDGE_BUDGET_PER_NODE: usize = 4;
const MAX_EDGE_BUDGET: usize = 400;
const MAX_HOPS: u8 = 3;

const SNAPSHOT_CONFIG: &str = "Framework/backend/runtime-contract/exchange-model-snapshot.json";
const RELATION_CONFIG: &str = "Framework/backend/crud/relation-index.tsv";
const SEMANTIC_CONFIG: &str = "Framework/backend/crud/semantic-index.tsv";
const DIMENSION_CONFIG: &str =
    "Framework/backend/runtime-contract/exchange-model-snapshot.json#dimensions";

/// 校验图查询参数（先于任何产物读取执行）；返回解析后的边类型过滤。
pub fn validate_graph_query(query: &GraphQuery) -> Result<Option<Vec<GraphEdgeKind>>, String> {
    if let Some(seed) = query.seed.as_deref() {
        validate_seed_syntax(seed)?;
    }
    let limit = query.limit.unwrap_or(DEFAULT_NODE_LIMIT);
    if limit == 0 || limit > MAX_NODE_LIMIT {
        return Err(format!(
            "limit 必须在 1..={MAX_NODE_LIMIT} 之间（收到 {limit}）"
        ));
    }
    let hops = query.hops.unwrap_or(1);
    if hops == 0 || hops > MAX_HOPS {
        return Err(format!("hops 必须在 1..={MAX_HOPS} 之间（收到 {hops}）"));
    }
    let kinds = parse_kinds(query.kinds.as_deref())?;
    if query.mode == GraphMode::Neighborhood
        && query
            .seed
            .as_deref()
            .is_none_or(|seed| seed.trim().is_empty())
    {
        return Err("neighborhood 模式必须提供 seed".to_owned());
    }
    Ok(kinds)
}

fn validate_seed_syntax(seed: &str) -> Result<(), String> {
    if let Some(rest) = seed.strip_prefix("collection:") {
        if rest.trim().is_empty() {
            return Err(format!("collection seed 需要 collection:<table>：{seed}"));
        }
        return Ok(());
    }
    for prefix in ["field:", "relation:"] {
        if let Some(rest) = seed.strip_prefix(prefix) {
            let parts: Vec<&str> = rest.split(':').collect();
            if parts.len() != 2 || parts[0].trim().is_empty() || parts[1].trim().is_empty() {
                return Err(format!("{prefix} seed 需要 {prefix}<table>:<name>：{seed}"));
            }
            return Ok(());
        }
    }
    Ok(())
}

fn parse_kinds(raw: Option<&str>) -> Result<Option<Vec<GraphEdgeKind>>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut kinds: Vec<GraphEdgeKind> = Vec::new();
    for token in raw.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let kind: GraphEdgeKind =
            serde_json::from_value(serde_json::Value::String(token.to_owned()))
                .map_err(|_| format!("未知的图边类型：{token}"))?;
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    Ok((!kinds.is_empty()).then_some(kinds))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    lens: GraphLens,
    mode: GraphMode,
    seed: Option<String>,
    hops: Option<u8>,
    kinds: Option<String>,
    category: Option<String>,
    source_version: String,
    node_offset: usize,
    edge_offset: usize,
}

fn source_version(versions: &GraphSourceVersions) -> String {
    fn part(value: Option<&str>) -> &str {
        value.filter(|value| !value.is_empty()).unwrap_or("-")
    }
    format!(
        "{}|{}|{}|{}|{}",
        part(versions.snapshot_model_version.as_deref()),
        part(versions.snapshot_package_id.as_deref()),
        part(versions.relation_index_version.as_deref()),
        part(versions.semantic_index_version.as_deref()),
        part(versions.live_revision.as_deref()),
    )
}

fn encode_cursor(cursor: &Cursor) -> Result<String, String> {
    let payload = serde_json::to_vec(cursor).map_err(|error| format!("游标序列化失败：{error}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload))
}

fn decode_cursor(raw: &str, query: &GraphQuery, version: &str) -> Result<Cursor, String> {
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw.as_bytes())
        .map_err(|_| "游标无法解码".to_owned())?;
    let cursor: Cursor = serde_json::from_slice(&payload).map_err(|_| "游标格式无效".to_owned())?;
    if cursor.lens != query.lens {
        return Err("游标已失效：lens 不匹配".to_owned());
    }
    if cursor.mode != query.mode {
        return Err("游标已失效：mode 不匹配".to_owned());
    }
    if cursor.seed != query.seed {
        return Err("游标已失效：seed 不匹配".to_owned());
    }
    if cursor.hops != query.hops {
        return Err("游标已失效：hops 不匹配".to_owned());
    }
    if cursor.kinds != query.kinds {
        return Err("游标已失效：kinds 不匹配".to_owned());
    }
    if cursor.category != query.category {
        return Err("游标已失效：category 不匹配".to_owned());
    }
    if cursor.source_version != version {
        return Err("游标已失效：数据来源版本已变化".to_owned());
    }
    Ok(cursor)
}

fn published_source(
    table: Option<&str>,
    field: Option<&str>,
    config_path: &str,
    versions: &GraphSourceVersions,
) -> GraphSourceRef {
    GraphSourceRef {
        plane: GraphSourcePlane::Published,
        table: table.map(qualified),
        field: field.map(str::to_owned),
        config_path: Some(config_path.to_owned()),
        observed_at: None,
        model_version: versions.snapshot_model_version.clone(),
        package_id: versions.snapshot_package_id.clone(),
    }
}

fn approved_source(
    table: &str,
    field: Option<&str>,
    versions: &GraphSourceVersions,
) -> GraphSourceRef {
    GraphSourceRef {
        plane: GraphSourcePlane::Approved,
        table: Some(qualified(table)),
        field: field.map(str::to_owned),
        config_path: Some(SEMANTIC_CONFIG.to_owned()),
        observed_at: None,
        model_version: versions.snapshot_model_version.clone(),
        package_id: versions.snapshot_package_id.clone(),
    }
}

fn contract_source(table: Option<&str>, versions: &GraphSourceVersions) -> GraphSourceRef {
    GraphSourceRef {
        plane: GraphSourcePlane::Contract,
        table: table.map(qualified),
        field: None,
        config_path: Some(DIMENSION_CONFIG.to_owned()),
        observed_at: None,
        model_version: versions.snapshot_model_version.clone(),
        package_id: versions.snapshot_package_id.clone(),
    }
}

/// 发布表名统一限定到 `isahl`；ID 与跨层组合都用该稳定键。
fn qualified(table: &str) -> String {
    if table.starts_with("isahl.") {
        table.to_owned()
    } else {
        format!("isahl.{table}")
    }
}

fn collection_node_id(table: &str) -> String {
    format!("collection:{}", qualified(table))
}

fn field_node_id(table: &str, field: &str) -> String {
    format!("field:{}:{field}", qualified(table))
}

fn relation_node_id(table: &str, relation: &str) -> String {
    format!("relation:{}:{relation}", qualified(table))
}

fn term_node_id(table: &str, field: &str) -> String {
    format!("term:{}:{field}", qualified(table))
}

fn enum_node_id(table: &str, field: &str, code: &str) -> String {
    format!("enum:{}:{field}:{code}", qualified(table))
}

fn axis_node_id(axis: CoordinateAxis) -> String {
    format!("axis:{}", axis_wire(axis))
}

fn axis_wire(axis: CoordinateAxis) -> &'static str {
    match axis {
        CoordinateAxis::Scene => "scene",
        CoordinateAxis::Factor => "factor",
        CoordinateAxis::Function => "function",
    }
}

fn node_id(node: &GraphNode) -> &str {
    match node {
        GraphNode::Category(node) => &node.id,
        GraphNode::Collection(node) => &node.id,
        GraphNode::Field(node) => &node.id,
        GraphNode::Relation(node) => &node.id,
        GraphNode::CoordinateAxis(node) => &node.id,
        GraphNode::SemanticTerm(node) => &node.id,
        GraphNode::EnumValue(node) => &node.id,
        GraphNode::Unresolved(node) => &node.id,
    }
}

fn key_prefix(name: &str) -> Option<&'static str> {
    const PREFIXES: [&str; 8] = ["qk", "sk", "fk", "ck", "tk", "lk", "lv", "dk"];
    PREFIXES.into_iter().find(|prefix| {
        name.len() > prefix.len()
            && name.starts_with(prefix)
            && name.as_bytes()[prefix.len()] == b'_'
    })
}

/// 把关系索引里的 raw 关系键（`source.rel`）归一为 `isahl.source.rel`。
fn qualify_relation_key(raw: &str) -> String {
    if raw.starts_with("isahl.") {
        raw.to_owned()
    } else {
        format!("isahl.{raw}")
    }
}

/// 发布图投影错误：查询/游标无效 = 400，seed 不存在 = 404。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectGraphError {
    /// 查询参数、游标或图事实无法解析。
    Query(String),
    /// 请求的 seed 在发布侧不存在（另一侧可能仍有该事实）。
    NotFound {
        /// 可读错误。
        message: String,
        /// 缺失的 seed 类别。
        kind: GraphSeedKind,
    },
}

impl std::fmt::Display for ProjectGraphError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Query(message) => formatter.write_str(message),
            Self::NotFound { message, .. } => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ProjectGraphError {}

fn classify_graph_error(message: String) -> ProjectGraphError {
    if message.contains("字段 seed 不存在") || message.contains("字段 seed 的集合不存在")
    {
        ProjectGraphError::NotFound {
            message,
            kind: GraphSeedKind::Field,
        }
    } else if message.contains("关系 seed 不存在") {
        ProjectGraphError::NotFound {
            message,
            kind: GraphSeedKind::Relation,
        }
    } else if message.contains("seed 集合不存在") {
        ProjectGraphError::NotFound {
            message,
            kind: GraphSeedKind::Collection,
        }
    } else {
        ProjectGraphError::Query(message)
    }
}

/// 类型化投影入口：把内部可读字符串分类为 Query（400）/NotFound（404）。
pub fn project_typed(
    ontology: &ExchangeOntology,
    query: &GraphQuery,
) -> Result<GraphProjection, ProjectGraphError> {
    project(ontology, query).map_err(classify_graph_error)
}

/// 发布图投影入口。错误一律返回查询/参数层面的可读字符串；产物不可用由调用方
/// 在加载 [`ExchangeOntology`] 时处理。
pub(crate) fn project(
    ontology: &ExchangeOntology,
    query: &GraphQuery,
) -> Result<GraphProjection, String> {
    let kinds = validate_graph_query(query)?;
    let versions = published_versions(ontology);
    let version = source_version(&versions);
    let cursor = query
        .cursor
        .as_deref()
        .map(|raw| decode_cursor(raw, query, &version))
        .transpose()?;
    let node_offset = cursor.as_ref().map_or(0, |cursor| cursor.node_offset);
    let edge_offset = cursor.as_ref().map_or(0, |cursor| cursor.edge_offset);
    let limit = query.limit.unwrap_or(DEFAULT_NODE_LIMIT);
    let edge_budget = limit
        .saturating_mul(EDGE_BUDGET_PER_NODE)
        .min(MAX_EDGE_BUDGET);

    let snapshot = ontology.snapshot();
    let catalog = Catalog::new(snapshot);
    let seed = query
        .seed
        .as_deref()
        .map(|seed| catalog.resolve_seed(seed))
        .transpose()?
        .flatten();
    let seed_table = seed.as_ref().map(|seed| seed.table.clone());

    if query.mode == GraphMode::Neighborhood && seed_table.is_none() {
        return Err(match query.seed.as_deref() {
            None => "neighborhood 模式必须提供 seed".to_owned(),
            Some(seed) => format!("seed 集合不存在或无法唯一解析：{seed}"),
        });
    }

    let structural = query.lens != GraphLens::Semantic;
    let semantics = query.lens != GraphLens::Metadata;
    let overview = query.mode == GraphMode::Overview;

    // ---- 选集合 ----
    let mut selected: BTreeSet<String> = if overview {
        if query.lens == GraphLens::Semantic {
            catalog.semantic_tables(snapshot)
        } else {
            catalog.non_leaf_tables()
        }
    } else {
        catalog.neighborhood(seed_table.as_deref(), structural, query)
    };
    if let Some(seed) = &seed_table {
        selected.insert(seed.clone());
    }
    if query.category.is_some() {
        // 发布快照没有类目声明；类目过滤在 published 面必然为空集，不猜测。
        selected.clear();
    }

    // ---- 选字段 ----
    let mut field_tables: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for table in &selected {
        let Some(concept) = catalog.concept(table) else {
            continue;
        };
        let bindings = ontology.semantics_by_collection.get(table);
        let names: Vec<String> = concept
            .fields
            .iter()
            .filter(|field| {
                if !structural {
                    return bindings.is_some_and(|entries| {
                        entries.iter().any(|idx| {
                            snapshot.semantics[*idx].target.field.as_deref() == Some(&field.name)
                        })
                    });
                }
                if overview {
                    // metadata/mapping overview 不装载字段；mapping 只补语义绑定字段。
                    semantics
                        && bindings.is_some_and(|entries| {
                            entries.iter().any(|idx| {
                                snapshot.semantics[*idx].target.field.as_deref()
                                    == Some(&field.name)
                            })
                        })
                } else {
                    true
                }
            })
            .map(|field| field.name.clone())
            .collect();
        if !names.is_empty() {
            field_tables.insert(table.clone(), names);
        }
    }

    // ---- 选关系（结构镜头的邻域）----
    // 源集合选中的关系一律进入投影；已知目标补进选中集，未知目标由 unresolved 节点承载。
    let mut relation_indices: BTreeSet<usize> = BTreeSet::new();
    if structural && !overview {
        let mut extra_targets: Vec<String> = Vec::new();
        for (idx, relation) in snapshot.relations.iter().enumerate() {
            if !selected.contains(&relation.from.collection) {
                continue;
            }
            relation_indices.insert(idx);
            if catalog.contains(&relation.to.collection) {
                extra_targets.push(relation.to.collection.clone());
            }
        }
        for target in extra_targets {
            selected.insert(target);
        }
    }
    let mut junction_tables: BTreeSet<String> = BTreeSet::new();
    for idx in &relation_indices {
        if let Some(detail) = ontology
            .relation_details
            .get(&snapshot.relations[*idx].name)
        {
            if let Some(junction) = detail.junction() {
                junction_tables.insert(junction.to_owned());
            }
        }
    }
    for table in &junction_tables {
        if catalog.contains(table) {
            selected.insert(table.clone());
        }
    }

    // ---- 节点 ----
    let mut nodes: BTreeMap<String, GraphNode> = BTreeMap::new();
    let leaf_tables = catalog.leaf_tables();
    let leaf_counts = if overview {
        catalog.overview_leaf_counts()
    } else {
        HashMap::new()
    };
    for table in &selected {
        let Some(concept) = catalog.concept(table) else {
            continue;
        };
        let is_leaf = leaf_tables.contains(table);
        nodes.insert(
            collection_node_id(table),
            GraphNode::Collection(GraphCollectionNode {
                presence: None,
                id: collection_node_id(table),
                table: qualified(table),
                title: Some(concept.name.clone()),
                category: None,
                is_leaf,
                leaf_count: (overview && !is_leaf)
                    .then(|| leaf_counts.get(table).copied().unwrap_or(0)),
                sources: vec![published_source(
                    Some(table),
                    None,
                    SNAPSHOT_CONFIG,
                    &versions,
                )],
            }),
        );
    }
    for (table, names) in &field_tables {
        let Some(concept) = catalog.concept(table) else {
            continue;
        };
        for name in names {
            let Some(field) = concept.fields.iter().find(|field| &field.name == name) else {
                continue;
            };
            nodes.insert(
                field_node_id(table, name),
                GraphNode::Field(GraphFieldNode {
                    presence: None,
                    id: field_node_id(table, name),
                    table: qualified(table),
                    name: name.clone(),
                    data_type: Some(field.data_type.clone()),
                    is_required: !field.nullable,
                    inherited_from: None,
                    sources: vec![published_source(
                        Some(table),
                        Some(name),
                        SNAPSHOT_CONFIG,
                        &versions,
                    )],
                }),
            );
        }
    }

    let mut unresolved: BTreeMap<String, GraphSourceRef> = BTreeMap::new();
    let mut plans: Vec<RelationPlan> = Vec::new();
    for idx in &relation_indices {
        let relation = &snapshot.relations[*idx];
        let short = relation_short(&relation.name, &relation.from.collection);
        let detail = ontology.relation_details.get(&relation.name);
        let plan = RelationPlan::new(
            ontology,
            relation,
            short,
            detail,
            &versions,
            &catalog,
            &mut unresolved,
        );
        let target_known = catalog.contains(&relation.to.collection);
        if !target_known {
            unresolved
                .entry(qualified(&relation.to.collection))
                .or_insert_with(|| {
                    published_source(
                        Some(&relation.from.collection),
                        Some(&plan.node.name),
                        RELATION_CONFIG,
                        &versions,
                    )
                });
        }
        nodes.insert(plan.node_id.clone(), GraphNode::Relation(plan.node.clone()));
        plans.push(plan);
    }
    for (table, source) in &unresolved {
        nodes.insert(
            format!("unresolved:{table}"),
            GraphNode::Unresolved(GraphUnresolvedNode {
                presence: None,
                id: format!("unresolved:{table}"),
                reason: "reference-target-not-declared".to_owned(),
                sources: vec![source.clone()],
            }),
        );
    }

    // 坐标轴：只取 snapshot dimensions（contract plane），仅三轴。
    let axes: Vec<CoordinateAxis> = {
        let mut seen = BTreeSet::new();
        snapshot
            .dimensions
            .iter()
            .copied()
            .filter(|axis| seen.insert(*axis))
            .collect()
    };
    for axis in &axes {
        nodes.insert(
            axis_node_id(*axis),
            GraphNode::CoordinateAxis(GraphCoordinateAxisNode {
                presence: None,
                id: axis_node_id(*axis),
                axis: *axis,
                sources: vec![contract_source(None, &versions)],
            }),
        );
    }

    // 语义术语与枚举：只取 snapshot approved 绑定。
    let mut bindings: Vec<Binding> = Vec::new();
    for semantic in &snapshot.semantics {
        let table = &semantic.target.collection;
        if !selected.contains(table) {
            continue;
        }
        let Some(field) = semantic.target.field.as_deref() else {
            continue;
        };
        let Some(concept) = catalog.concept(table) else {
            continue;
        };
        if !concept.fields.iter().any(|entry| entry.name == field) {
            continue;
        }
        bindings.push(Binding {
            table: table.clone(),
            field: field.to_owned(),
            term: semantic.term.clone(),
        });
    }
    for binding in &bindings {
        let detail = ontology
            .semantic_details
            .get(&(binding.table.clone(), binding.field.clone()));
        let matched = detail.and_then(|detail| {
            detail
                .terms
                .iter()
                .find(|term| term.name == binding.term)
                .or_else(|| detail.terms.first())
        });
        let aliases: Vec<String> = detail
            .map(|detail| {
                detail
                    .terms
                    .iter()
                    .flat_map(|term| std::iter::once(&term.name).chain(term.synonyms.iter()))
                    .filter(|alias| !alias.is_empty())
                    .cloned()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        let term_id = term_node_id(&binding.table, &binding.field);
        nodes.insert(
            term_id.clone(),
            GraphNode::SemanticTerm(GraphSemanticTermNode {
                presence: None,
                id: term_id,
                term: binding.term.clone(),
                definition: matched.map(|term| term.definition.clone()),
                synonyms: matched
                    .map(|term| term.synonyms.clone())
                    .unwrap_or_default(),
                aliases,
                sources: vec![approved_source(
                    &binding.table,
                    Some(&binding.field),
                    &versions,
                )],
            }),
        );
        if let Some(detail) = detail {
            for value in &detail.enum_values {
                let id = enum_node_id(&binding.table, &binding.field, &value.code);
                nodes.insert(
                    id.clone(),
                    GraphNode::EnumValue(GraphEnumValueNode {
                        presence: None,
                        id,
                        value: value.code.clone(),
                        label: Some(value.label.clone()),
                        sources: vec![approved_source(
                            &binding.table,
                            Some(&binding.field),
                            &versions,
                        )],
                    }),
                );
            }
        }
    }

    // ---- 边 ----
    let mut edges: BTreeMap<String, GraphEdge> = BTreeMap::new();
    for table in &selected {
        let Some(concept) = catalog.concept(table) else {
            continue;
        };
        for parent in &concept.parents {
            let Some(parent_table) = catalog.table_by_name(parent) else {
                continue;
            };
            if !selected.contains(parent_table) {
                continue;
            }
            edges.insert(
                format!("is-a:{}->{}", qualified(table), qualified(parent_table)),
                GraphEdge {
                    presence: None,
                    id: format!("is-a:{}->{}", qualified(table), qualified(parent_table)),
                    kind: GraphEdgeKind::IsA,
                    source: collection_node_id(table),
                    target: collection_node_id(parent_table),
                    label: None,
                    derivation: GraphDerivation::None,
                    reference: None,
                    inherited_from: None,
                    sources: vec![published_source(
                        Some(table),
                        None,
                        SNAPSHOT_CONFIG,
                        &versions,
                    )],
                },
            );
        }
    }
    for (table, names) in &field_tables {
        if !structural && overview {
            break;
        }
        for name in names {
            let source_id = field_node_id(table, name);
            if !nodes.contains_key(&source_id) {
                continue;
            }
            edges.insert(
                format!("declares:{}:{name}", qualified(table)),
                GraphEdge {
                    presence: None,
                    id: format!("declares:{}:{name}", qualified(table)),
                    kind: GraphEdgeKind::Declares,
                    source: collection_node_id(table),
                    target: source_id,
                    label: Some(name.clone()),
                    derivation: GraphDerivation::None,
                    reference: None,
                    inherited_from: None,
                    sources: vec![published_source(
                        Some(table),
                        Some(name),
                        SNAPSHOT_CONFIG,
                        &versions,
                    )],
                },
            );
        }
    }
    for plan in &plans {
        plan.push_edges(&mut edges, &catalog, &versions);
    }
    for table in &selected {
        let Some(concept) = catalog.concept(table) else {
            continue;
        };
        for axis in &axes {
            let field = format!("dk_{}", axis_wire(*axis));
            if !concept.fields.iter().any(|entry| entry.name == field) {
                continue;
            }
            edges.insert(
                format!("has-axis:{}:{}", qualified(table), axis_wire(*axis)),
                GraphEdge {
                    presence: None,
                    id: format!("has-axis:{}:{}", qualified(table), axis_wire(*axis)),
                    kind: GraphEdgeKind::HasAxis,
                    source: collection_node_id(table),
                    target: axis_node_id(*axis),
                    label: None,
                    derivation: GraphDerivation::None,
                    reference: None,
                    inherited_from: None,
                    sources: vec![contract_source(Some(table), &versions)],
                },
            );
        }
    }
    for binding in &bindings {
        let term_id = term_node_id(&binding.table, &binding.field);
        if !nodes.contains_key(&term_id) {
            continue;
        }
        let field_id = field_node_id(&binding.table, &binding.field);
        let (origin, id) = if nodes.contains_key(&field_id) {
            (
                field_id.clone(),
                format!("defined-by:{field_id}->{term_id}"),
            )
        } else {
            let collection_id = collection_node_id(&binding.table);
            (
                collection_id.clone(),
                format!("defined-by:{collection_id}->{term_id}"),
            )
        };
        edges.insert(
            id.clone(),
            GraphEdge {
                presence: None,
                id,
                kind: GraphEdgeKind::DefinedBy,
                source: origin,
                target: term_id,
                label: Some(binding.term.clone()),
                derivation: GraphDerivation::None,
                reference: None,
                inherited_from: None,
                sources: vec![approved_source(
                    &binding.table,
                    Some(&binding.field),
                    &versions,
                )],
            },
        );
        if let Some(detail) = ontology
            .semantic_details
            .get(&(binding.table.clone(), binding.field.clone()))
        {
            for value in &detail.enum_values {
                let enum_id = enum_node_id(&binding.table, &binding.field, &value.code);
                if !nodes.contains_key(&enum_id) || !nodes.contains_key(&field_id) {
                    continue;
                }
                edges.insert(
                    format!("has-value:{field_id}->{enum_id}"),
                    GraphEdge {
                        presence: None,
                        id: format!("has-value:{field_id}->{enum_id}"),
                        kind: GraphEdgeKind::HasValue,
                        source: field_id.clone(),
                        target: enum_id,
                        label: Some(value.label.clone()),
                        derivation: GraphDerivation::None,
                        reference: None,
                        inherited_from: None,
                        sources: vec![approved_source(
                            &binding.table,
                            Some(&binding.field),
                            &versions,
                        )],
                    },
                );
            }
        }
    }

    // ---- kinds 过滤（只过滤边，与 live provider 一致）----
    let mut edge_list: Vec<GraphEdge> = edges.into_values().collect();
    if let Some(kinds) = &kinds {
        edge_list.retain(|edge| kinds.contains(&edge.kind));
    }
    edge_list.sort_by(|left, right| edge_budget_order(query.lens, left, right));

    // ---- 分页：seed 固定首页；边序列独立于节点页，端点用 halo 补齐 ----
    let total_nodes = nodes.len();
    let mut node_list: Vec<GraphNode> = nodes.values().cloned().collect();
    node_list.sort_by(|left, right| node_id(left).cmp(node_id(right)));

    let all_edges: Vec<GraphEdge> = {
        let mut edges: Vec<GraphEdge> = edge_list
            .into_iter()
            .filter(|edge| nodes.contains_key(&edge.source) && nodes.contains_key(&edge.target))
            .collect();
        edges.sort_by(|left, right| edge_budget_order(query.lens, left, right));
        edges
    };
    let total_edges = all_edges.len();

    let pinned_id = seed.as_ref().map(|seed| {
        seed.exact
            .clone()
            .unwrap_or_else(|| collection_node_id(&seed.table))
    });
    let pinned: Option<GraphNode> = pinned_id.as_ref().and_then(|id| nodes.get(id).cloned());
    if pinned.is_none() {
        if let Some(seed) = seed.as_ref().filter(|seed| seed.exact.is_some()) {
            return Err(format!(
                "seed 节点不在投影中：{}",
                query.seed.as_deref().unwrap_or(&seed.table)
            ));
        }
    }
    let normal: Vec<GraphNode> = node_list
        .into_iter()
        .filter(|node| Some(node_id(node)) != pinned.as_ref().map(node_id))
        .collect();
    let page_normal: Vec<GraphNode> = normal
        .iter()
        .skip(node_offset)
        .take(limit)
        .cloned()
        .collect();
    let nodes_returned = page_normal.len();
    let mut page_nodes: Vec<GraphNode> = Vec::new();
    if node_offset == 0 {
        if let Some(pin) = pinned {
            page_nodes.push(pin);
        }
    }
    page_nodes.extend(page_normal);

    // 边页从完整可见边序列切片，不随节点页漂移；两端节点以 halo 补齐。
    let page_edges: Vec<GraphEdge> = all_edges
        .iter()
        .skip(edge_offset)
        .take(edge_budget)
        .cloned()
        .collect();
    let mut page_ids: HashSet<String> = page_nodes
        .iter()
        .map(|node| node_id(node).to_owned())
        .collect();
    for edge in &page_edges {
        for endpoint in [&edge.source, &edge.target] {
            if page_ids.contains(endpoint) {
                continue;
            }
            let Some(node) = nodes.get(endpoint) else {
                continue;
            };
            page_ids.insert(endpoint.clone());
            page_nodes.push(node.clone());
        }
    }

    let truncated = node_offset + nodes_returned < normal.len()
        || edge_offset + page_edges.len() < all_edges.len();
    let next_cursor = if truncated {
        Some(encode_cursor(&Cursor {
            lens: query.lens,
            mode: query.mode,
            seed: query.seed.clone(),
            hops: query.hops,
            kinds: query.kinds.clone(),
            category: query.category.clone(),
            source_version: version,
            node_offset: node_offset + nodes_returned,
            edge_offset: edge_offset + page_edges.len(),
        })?)
    } else {
        None
    };

    let semantic_bindings: Vec<GraphSemanticBinding> = snapshot
        .semantics
        .iter()
        .map(|semantic| {
            let mut ancestors = Vec::new();
            let mut seen = BTreeSet::new();
            let mut frontier = vec![semantic.target.collection.clone()];
            while let Some(current) = frontier.pop() {
                let Some(concept) = catalog.concept(&current) else {
                    continue;
                };
                for parent in &concept.parents {
                    let Some(parent_table) = catalog.by_name.get(parent) else {
                        continue;
                    };
                    if seen.insert(parent_table.clone()) {
                        ancestors.push(qualified(parent_table));
                        frontier.push(parent_table.clone());
                    }
                }
            }
            GraphSemanticBinding {
                collection: qualified(&semantic.target.collection),
                field: semantic.target.field.clone(),
                term: Some(semantic.term.clone()),
                ancestors,
                sources: vec![approved_source(
                    &semantic.target.collection,
                    semantic.target.field.as_deref(),
                    &versions,
                )],
            }
        })
        .collect();
    Ok(GraphProjection {
        semantic_bindings,
        declared_fields: Some(declared_field_total(snapshot)),
        contract_version: CONTRACT_VERSION.to_owned(),
        lens: query.lens,
        mode: query.mode,
        seed: query.seed.clone(),
        source_versions: versions,
        page: GraphPage {
            total_nodes: Some(total_nodes),
            returned_nodes: page_nodes.len(),
            total_edges: Some(total_edges),
            returned_edges: page_edges.len(),
            truncated,
            next_cursor,
        },
        nodes: page_nodes,
        edges: page_edges,
    })
}

/// 发布快照声明的字段总数（全部概念的字段声明之和）。
///
/// 快照是完整发布面，因此总数与语义绑定、镜头、kind/category 过滤和分页无关；
/// 它是语义覆盖率的分母，绝不等于本次投影的字段节点数或绑定数。无法从快照给出
/// 总数的手搓投影保持 `None`，不虚构。
fn declared_field_total(snapshot: &ModelSnapshot) -> u64 {
    snapshot
        .concepts
        .iter()
        .map(|concept| concept.fields.len() as u64)
        .sum()
}

/// published 来源版本：只填发布面，live 面留空。
///
/// fresh 仅当 snapshot 的 model/package 与 relation-index、semantic-index 三者版本
/// 全部可得且相等；任一缺失/不可解析为 unknown，版本不一致为 stale。
fn published_versions(ontology: &ExchangeOntology) -> GraphSourceVersions {
    let snapshot = ontology.snapshot();
    let model = Some(snapshot.model_version.clone()).filter(|value| !value.trim().is_empty());
    let package = Some(snapshot.package_id.clone()).filter(|value| !value.trim().is_empty());
    let relation = ontology
        .relation_index_version
        .clone()
        .filter(|value| !value.trim().is_empty());
    let semantic = ontology
        .semantic_index_version
        .clone()
        .filter(|value| !value.trim().is_empty());
    let freshness = match (&model, &package, &relation, &semantic) {
        (Some(model), Some(_), Some(relation), Some(semantic)) => {
            if model == relation && model == semantic {
                GraphFreshness::Fresh
            } else {
                GraphFreshness::Stale
            }
        }
        _ => GraphFreshness::Unknown,
    };
    GraphSourceVersions {
        live_revision: None,
        live_observed_at: None,
        snapshot_model_version: model,
        snapshot_package_id: package,
        relation_index_version: relation,
        semantic_index_version: semantic,
        freshness,
    }
}

fn relation_short(name: &str, source: &str) -> String {
    name.strip_prefix(&format!("{source}."))
        .unwrap_or(name)
        .to_owned()
}

struct Catalog<'a> {
    snapshot: &'a ModelSnapshot,
    tables: HashSet<String>,
    by_name: HashMap<String, String>,
    children: HashMap<String, Vec<String>>,
}

impl<'a> Catalog<'a> {
    fn new(snapshot: &'a ModelSnapshot) -> Self {
        let mut tables = HashSet::with_capacity(snapshot.concepts.len());
        let mut by_name = HashMap::with_capacity(snapshot.concepts.len());
        for concept in &snapshot.concepts {
            tables.insert(concept.table.clone());
            by_name.insert(concept.name.clone(), concept.table.clone());
        }
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for concept in &snapshot.concepts {
            for parent in &concept.parents {
                if let Some(parent_table) = by_name.get(parent) {
                    children
                        .entry(parent_table.clone())
                        .or_default()
                        .push(concept.table.clone());
                }
            }
        }
        Self {
            snapshot,
            tables,
            by_name,
            children,
        }
    }

    fn contains(&self, table: &str) -> bool {
        self.tables.contains(table)
    }

    fn concept(&self, table: &str) -> Option<&'a SnapshotConcept> {
        self.snapshot
            .concepts
            .iter()
            .find(|concept| concept.table == table)
    }

    fn table_by_name(&self, name: &str) -> Option<&String> {
        self.by_name.get(name)
    }

    /// 解析 seed：集合 pin 集合节点；`field:`/`relation:` seed 必须精确存在，
    /// 否则返回查询错误（不静默退回集合）。
    fn resolve_seed(&self, seed: &str) -> Result<Option<Seed>, String> {
        let raw = seed.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        let (kind, rest) = if let Some(rest) = raw.strip_prefix("collection:") {
            ("collection", rest)
        } else if let Some(rest) = raw.strip_prefix("field:") {
            ("field", rest)
        } else if let Some(rest) = raw.strip_prefix("relation:") {
            ("relation", rest)
        } else {
            ("collection", raw)
        };
        let rest = rest.strip_prefix("isahl.").unwrap_or(rest);
        match kind {
            "field" => {
                let Some((table, field)) = rest.split_once(':') else {
                    return Err(format!("字段 seed 需要 field:<table>:<name>：{seed}"));
                };
                let Some(concept) = self.concept(table) else {
                    return Err(format!("字段 seed 的集合不存在：{seed}"));
                };
                if !concept.fields.iter().any(|entry| entry.name == field) {
                    return Err(format!("字段 seed 不存在：{seed}"));
                }
                Ok(Some(Seed {
                    table: table.to_owned(),
                    exact: Some(field_node_id(table, field)),
                }))
            }
            "relation" => {
                let Some((table, relation)) = rest.split_once(':') else {
                    return Err(format!("关系 seed 需要 relation:<table>:<name>：{seed}"));
                };
                let key = format!("{table}.{relation}");
                if !self
                    .snapshot
                    .relations
                    .iter()
                    .any(|entry| entry.name == key)
                {
                    return Err(format!("关系 seed 不存在：{seed}"));
                }
                Ok(Some(Seed {
                    table: table.to_owned(),
                    exact: Some(relation_node_id(table, relation)),
                }))
            }
            _ => {
                let table = rest.split(':').next().unwrap_or(rest);
                Ok(self.contains(table).then(|| Seed {
                    table: table.to_owned(),
                    exact: None,
                }))
            }
        }
    }

    fn parent_tables(&self, table: &str) -> Vec<String> {
        self.concept(table)
            .map(|concept| {
                concept
                    .parents
                    .iter()
                    .filter_map(|parent| self.by_name.get(parent).cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn non_leaf_tables(&self) -> BTreeSet<String> {
        let leaves = self.leaf_tables();
        self.tables
            .iter()
            .filter(|table| !leaves.contains(*table))
            .cloned()
            .collect()
    }

    fn leaf_tables(&self) -> HashSet<String> {
        let mut parents: HashSet<String> = HashSet::new();
        for concept in &self.snapshot.concepts {
            for parent in &concept.parents {
                if let Some(table) = self.by_name.get(parent) {
                    parents.insert(table.clone());
                }
            }
        }
        self.tables
            .iter()
            .filter(|table| !parents.contains(*table))
            .cloned()
            .collect()
    }

    fn overview_leaf_counts(&self) -> HashMap<String, usize> {
        let mut memo: HashMap<String, BTreeSet<String>> = HashMap::new();
        let leaves = self.leaf_tables();
        for table in self.non_leaf_tables() {
            self.collect_leaves(&table, &leaves, &mut memo);
        }
        memo.into_iter()
            .map(|(table, leaves)| (table, leaves.len()))
            .collect()
    }

    fn collect_leaves(
        &self,
        table: &str,
        leaves: &HashSet<String>,
        memo: &mut HashMap<String, BTreeSet<String>>,
    ) -> BTreeSet<String> {
        if let Some(cached) = memo.get(table) {
            return cached.clone();
        }
        let mut out: BTreeSet<String> = BTreeSet::new();
        if leaves.contains(table) {
            out.insert(table.to_owned());
            memo.insert(table.to_owned(), out.clone());
            return out;
        }
        for child in self.children.get(table).into_iter().flatten() {
            out.extend(self.collect_leaves(child, leaves, memo));
        }
        memo.insert(table.to_owned(), out.clone());
        out
    }

    fn bound_tables(&self, snapshot: &ModelSnapshot) -> BTreeSet<String> {
        snapshot
            .semantics
            .iter()
            .map(|semantic| semantic.target.collection.clone())
            .filter(|table| self.contains(table))
            .collect()
    }

    /// Semantic lens scope: approved-bound collections plus their ancestor closure.
    ///
    /// A bound collection must keep its `is-a` skeleton, otherwise the published
    /// projection cannot show inheritance the approved bindings refer to.
    fn semantic_tables(&self, snapshot: &ModelSnapshot) -> BTreeSet<String> {
        let mut selected = self.bound_tables(snapshot);
        let mut frontier: Vec<String> = selected.iter().cloned().collect();
        while let Some(current) = frontier.pop() {
            for parent in self.parent_tables(&current) {
                if selected.insert(parent.clone()) {
                    frontier.push(parent);
                }
            }
        }
        selected
    }

    fn neighborhood(
        &self,
        seed: Option<&str>,
        structural: bool,
        query: &GraphQuery,
    ) -> BTreeSet<String> {
        let Some(seed) = seed else {
            return BTreeSet::new();
        };
        let hops = query.hops.unwrap_or(1);
        let cap = query
            .limit
            .unwrap_or(DEFAULT_NODE_LIMIT)
            .saturating_mul(2)
            .max(2);
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut frontier: Vec<String> = vec![seed.to_owned()];
        visited.insert(seed.to_owned());
        for _depth in 0..hops {
            let mut next: Vec<String> = Vec::new();
            for current in &frontier {
                let mut neighbors = self.parent_tables(current);
                neighbors.extend(self.children.get(current).cloned().unwrap_or_default());
                if structural {
                    for relation in &self.snapshot.relations {
                        if relation.from.collection == *current {
                            neighbors.push(relation.to.collection.clone());
                        } else if relation.to.collection == *current {
                            neighbors.push(relation.from.collection.clone());
                        }
                    }
                }
                for neighbor in neighbors {
                    if !self.contains(&neighbor) || visited.contains(&neighbor) {
                        continue;
                    }
                    if visited.len() >= cap {
                        return visited;
                    }
                    visited.insert(neighbor.clone());
                    next.push(neighbor);
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        visited
    }
}

struct Binding {
    table: String,
    field: String,
    term: String,
}

/// 已解析的 seed：`exact` 为精确字段/关系节点，集合 seed 为 `None`。
struct Seed {
    table: String,
    exact: Option<String>,
}

struct RelationPlan {
    node_id: String,
    node: GraphRelationNode,
    source_table: String,
    target_table: String,
    junction_table: Option<String>,
    reference: Option<GraphReference>,
    declaring_field: Option<String>,
    sources: Vec<GraphSourceRef>,
}

impl RelationPlan {
    #[allow(clippy::too_many_arguments)]
    fn new(
        ontology: &ExchangeOntology,
        relation: &runtime_contract::exchange::SnapshotRelation,
        short: String,
        detail: Option<&crate::RelationDetail>,
        versions: &GraphSourceVersions,
        catalog: &Catalog<'_>,
        unresolved: &mut BTreeMap<String, GraphSourceRef>,
    ) -> Self {
        let source_table = relation.from.collection.clone();
        let target_table = relation.to.collection.clone();
        let source = published_source(Some(&source_table), Some(&short), RELATION_CONFIG, versions);

        let (mechanism, storage, physical_key, left_key, right_key, local_key, target_key) =
            match detail {
                Some(detail) if detail.kind == "Junction" => {
                    let left = detail.junction_left().to_owned();
                    let right = detail.junction_right().to_owned();
                    (
                        "r".to_owned(),
                        GraphStorage::Junction,
                        String::new(),
                        left,
                        right,
                        None,
                        None,
                    )
                }
                Some(detail) if detail.kind == "Reverse" => {
                    let target_key = detail.target_key_or_id().to_owned();
                    (
                        "rr".to_owned(),
                        GraphStorage::TargetKey,
                        target_key.clone(),
                        "id".to_owned(),
                        target_key.clone(),
                        Some("id".to_owned()),
                        Some(target_key),
                    )
                }
                Some(detail) if detail.kind == "ArrayFk" => {
                    let array = detail
                        .local_array()
                        .map(str::to_owned)
                        .unwrap_or_else(|| detail.local_key_or_id().to_owned());
                    let kind = key_prefix(&array)
                        .or_else(|| key_prefix(&short))
                        .unwrap_or("fk")
                        .to_owned();
                    (
                        kind,
                        GraphStorage::LocalArray,
                        array.clone(),
                        array.clone(),
                        "id".to_owned(),
                        Some(array),
                        None,
                    )
                }
                Some(detail) => {
                    let local = detail.local_key_or_id().to_owned();
                    let kind = key_prefix(&local)
                        .or_else(|| key_prefix(&short))
                        .unwrap_or("fk")
                        .to_owned();
                    (
                        kind,
                        GraphStorage::LocalKey,
                        local.clone(),
                        local,
                        "id".to_owned(),
                        None,
                        None,
                    )
                }
                None => {
                    let (mechanism, storage, physical) = match relation.mechanism {
                        runtime_contract::exchange::RelationMechanism::Fk => {
                            ("fk".to_owned(), GraphStorage::LocalKey, "id".to_owned())
                        }
                        runtime_contract::exchange::RelationMechanism::R => {
                            ("r".to_owned(), GraphStorage::Junction, String::new())
                        }
                        runtime_contract::exchange::RelationMechanism::Rr => {
                            ("rr".to_owned(), GraphStorage::TargetKey, "id".to_owned())
                        }
                    };
                    (
                        mechanism,
                        storage,
                        physical.clone(),
                        physical,
                        "id".to_owned(),
                        None,
                        None,
                    )
                }
            };

        let junction_table = detail
            .and_then(|detail| detail.junction())
            .map(str::to_owned);
        let reference_kind = key_prefix(&physical_key)
            .or_else(|| key_prefix(&short))
            .unwrap_or("fk")
            .to_owned();
        let declaring_field = catalog
            .concept(&source_table)
            .filter(|concept| concept.fields.iter().any(|field| field.name == short))
            .map(|_| short.clone());
        let reference = declaring_field.as_ref().map(|_| GraphReference {
            reference_kind,
            storage,
            physical_key: physical_key.clone(),
            target_table: qualified(&target_table),
            inherited_from: None,
        });
        let duals = ontology
            .dual_by_key
            .get(&relation.name)
            .map(|dual| vec![qualify_relation_key(dual)])
            .unwrap_or_default();
        let node = GraphRelationNode {
            presence: None,
            id: relation_node_id(&source_table, &short),
            name: short.clone(),
            mechanism,
            card: detail
                .map(|detail| detail.card.clone())
                .filter(|card| !card.is_empty()),
            junction_table: junction_table.as_ref().map(|table| qualified(table)),
            left_key,
            right_key,
            junction_left_key: detail
                .filter(|detail| detail.kind == "Junction")
                .map(|detail| detail.junction_left().to_owned()),
            junction_right_key: detail
                .filter(|detail| detail.kind == "Junction")
                .map(|detail| detail.junction_right().to_owned()),
            local_key,
            target_key,
            dual_names: duals,
            sources: vec![source.clone()],
        };
        if !catalog.contains(&target_table) {
            unresolved
                .entry(qualified(&target_table))
                .or_insert_with(|| source.clone());
        }
        Self {
            node_id: node.id.clone(),
            node,
            source_table,
            target_table,
            junction_table,
            reference,
            declaring_field,
            sources: vec![source],
        }
    }

    fn push_edges(
        &self,
        edges: &mut BTreeMap<String, GraphEdge>,
        catalog: &Catalog<'_>,
        versions: &GraphSourceVersions,
    ) {
        let source = self.sources.first().cloned().unwrap_or_else(|| {
            published_source(Some(&self.source_table), None, RELATION_CONFIG, versions)
        });
        let target_node = if catalog.contains(&self.target_table) {
            collection_node_id(&self.target_table)
        } else {
            format!("unresolved:{}", qualified(&self.target_table))
        };
        if let Some(field) = &self.declaring_field {
            if let Some(reference) = &self.reference {
                let id = format!(
                    "reference:{}:{field}->{}",
                    qualified(&self.source_table),
                    qualified(&self.target_table)
                );
                edges.insert(
                    id.clone(),
                    GraphEdge {
                        presence: None,
                        id,
                        kind: GraphEdgeKind::Reference,
                        source: field_node_id(&self.source_table, field),
                        target: target_node.clone(),
                        label: Some(self.node.name.clone()),
                        derivation: GraphDerivation::None,
                        reference: Some(reference.clone()),
                        inherited_from: None,
                        sources: vec![source.clone()],
                    },
                );
            }
        }
        let left_id = format!(
            "relation-left:{}:{}",
            qualified(&self.source_table),
            self.node.name
        );
        edges.insert(
            left_id.clone(),
            GraphEdge {
                presence: None,
                id: left_id,
                kind: GraphEdgeKind::RelationLeft,
                source: collection_node_id(&self.source_table),
                target: self.node_id.clone(),
                label: None,
                derivation: GraphDerivation::None,
                reference: None,
                inherited_from: None,
                sources: vec![source.clone()],
            },
        );
        let right_id = format!(
            "relation-right:{}:{}->{}",
            qualified(&self.source_table),
            self.node.name,
            qualified(&self.target_table)
        );
        edges.insert(
            right_id.clone(),
            GraphEdge {
                presence: None,
                id: right_id,
                kind: GraphEdgeKind::RelationRight,
                source: self.node_id.clone(),
                target: target_node,
                label: None,
                derivation: GraphDerivation::None,
                reference: None,
                inherited_from: None,
                sources: vec![source.clone()],
            },
        );
        if let Some(junction) = &self.junction_table {
            if catalog.contains(junction) {
                let id = format!(
                    "stored-as:{}:{}->{}",
                    qualified(&self.source_table),
                    self.node.name,
                    qualified(junction)
                );
                edges.insert(
                    id.clone(),
                    GraphEdge {
                        presence: None,
                        id,
                        kind: GraphEdgeKind::StoredAs,
                        source: self.node_id.clone(),
                        target: collection_node_id(junction),
                        label: None,
                        derivation: GraphDerivation::None,
                        reference: None,
                        inherited_from: None,
                        sources: vec![source],
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build;
    use serde_json::{json, Value};

    fn concept(table: &str, parents: &[&str], fields: &[&str]) -> Value {
        json!({
            "name": table,
            "table": table,
            "parents": parents,
            "fields": fields
                .iter()
                .map(|name| json!({
                    "name": name,
                    "data_type": "text",
                    "nullable": false,
                }))
                .collect::<Vec<_>>(),
        })
    }

    fn relation(name: &str, from: &str, to: &str, mechanism: &str) -> Value {
        json!({
            "name": name,
            "from": { "collection": from, "field": null },
            "to": { "collection": to, "field": null },
            "mechanism": mechanism,
        })
    }

    fn semantic(collection: &str, field: &str, term: &str) -> Value {
        json!({
            "target": { "collection": collection, "field": field },
            "term": term,
        })
    }

    fn ontology(
        concepts: Vec<Value>,
        relations: Vec<Value>,
        semantics: Vec<Value>,
        dimensions: Vec<Value>,
        relation_index: &str,
        semantic_index: &str,
    ) -> ExchangeOntology {
        let snapshot = json!({
            "contract_version": "1.1.0",
            "model_version": "v0.0.1",
            "package_id": "pkg-test",
            "producer": { "name": "test", "version": "1" },
            "concepts": concepts,
            "relations": relations,
            "semantics": semantics,
            "dimensions": dimensions,
        });
        build(
            &snapshot.to_string(),
            relation_index,
            semantic_index,
            Vec::new(),
        )
        .expect("synthetic ontology must build")
    }

    fn query(lens: GraphLens, mode: GraphMode, seed: Option<&str>) -> GraphQuery {
        GraphQuery {
            lens,
            mode,
            seed: seed.map(str::to_owned),
            hops: Some(1),
            limit: Some(100),
            ..GraphQuery::default()
        }
    }

    fn relation_node<'a>(projection: &'a GraphProjection, id: &str) -> &'a GraphRelationNode {
        projection
            .nodes
            .iter()
            .find_map(|node| match node {
                GraphNode::Relation(relation) if relation.id == id => Some(relation),
                _ => None,
            })
            .unwrap_or_else(|| panic!("relation node {id} must be present"))
    }

    #[test]
    fn published_graph_preserves_real_relations_and_duals() {
        let rel_index = "\
E\tA\tlink1\tToMany\tJunction\tB\t-\t-\tjx\tref_left\tref_right\t-\tm2n
E\tA\tother\tToOne\tForward\tC\tfk_other\t-\t-\t-\t-\t-\tm2o
E\tB\tA\tToMany\tJunction\tA\t-\t-\tjx\tref_right\tref_left\t-\tm2n
";
        let ontology = ontology(
            vec![
                concept("A", &[], &["id", "link1", "other"]),
                concept("B", &[], &["id"]),
                concept("C", &[], &["id"]),
                concept("jx", &[], &["id", "ref_left", "ref_right"]),
            ],
            vec![
                relation("A.link1", "A", "B", "r"),
                relation("A.other", "A", "C", "fk"),
                relation("B.A", "B", "A", "r"),
            ],
            vec![],
            vec![],
            rel_index,
            "",
        );
        let projection = ontology
            .project_graph(&query(
                GraphLens::Metadata,
                GraphMode::Neighborhood,
                Some("collection:isahl.A"),
            ))
            .expect("published projection");

        let link = relation_node(&projection, "relation:isahl.A:link1");
        assert_eq!(link.mechanism, "r");
        assert_eq!(link.card.as_deref(), Some("ToMany"));
        assert_eq!(link.junction_table.as_deref(), Some("isahl.jx"));
        assert_eq!(link.left_key, "ref_left");
        assert_eq!(link.right_key, "ref_right");
        assert_eq!(link.junction_left_key.as_deref(), Some("ref_left"));
        assert_eq!(link.junction_right_key.as_deref(), Some("ref_right"));
        assert_eq!(link.dual_names, vec!["isahl.B.A"]);
        assert_eq!(link.sources.len(), 1);
        assert_eq!(link.sources[0].plane, GraphSourcePlane::Published);

        // 对偶声明不折叠：两条关系节点及方向都在图里。
        let dual = relation_node(&projection, "relation:isahl.B:A");
        assert_eq!(dual.dual_names, vec!["isahl.A.link1"]);
        assert!(projection.nodes.iter().any(|node| matches!(
            node,
            GraphNode::Collection(node) if node.id == "collection:isahl.A"
        )));
        assert!(projection.nodes.iter().any(|node| matches!(
            node,
            GraphNode::Collection(node) if node.id == "collection:isahl.B"
        )));

        // 真实目标不折叠，左右键与 junction 由关系节点承载。
        let forward = relation_node(&projection, "relation:isahl.A:other");
        assert_eq!(forward.mechanism, "fk");
        assert_eq!(forward.left_key, "fk_other");
        assert_eq!(forward.right_key, "id");
        assert!(forward.junction_table.is_none());

        let reference = projection
            .edges
            .iter()
            .find(|edge| edge.source == "field:isahl.A:other")
            .expect("reference edge");
        assert_eq!(reference.kind, GraphEdgeKind::Reference);
        assert_eq!(reference.target, "collection:isahl.C");
        let payload = reference.reference.as_ref().expect("reference payload");
        assert_eq!(payload.reference_kind, "fk");
        assert_eq!(payload.storage, GraphStorage::LocalKey);
        assert_eq!(payload.physical_key, "fk_other");
        assert_eq!(payload.target_table, "isahl.C");
        // relation 边不重复 mechanism/card/keys。
        for edge in projection.edges.iter().filter(|edge| {
            matches!(
                edge.kind,
                GraphEdgeKind::RelationLeft | GraphEdgeKind::RelationRight
            )
        }) {
            assert!(edge.reference.is_none());
        }
        assert!(projection.edges.iter().any(
            |edge| edge.kind == GraphEdgeKind::StoredAs && edge.target == "collection:isahl.jx"
        ));
    }

    #[test]
    fn semantics_use_only_explicit_approved_bindings() {
        let semantic_index = "\
S\tA\tterm_field\t共享定义\tcatalog_existing\tShared\u{1e}共享定义\u{1e}shared-alias\u{1d}共享别名\u{1f}Alternative\u{1e}替代定义\u{1e}替代同义\t
S\tB\tterm_field\t共享定义\tcatalog_existing\tShared\u{1e}共享定义\u{1e}\t
S\tC\tc_field\t待审\tpending\tPending\u{1e}\u{1e}\t
S\tD\td_field\t已拒\trejected\tRejected\u{1e}\u{1e}\t
";
        let ontology = ontology(
            vec![
                concept("A", &[], &["id", "term_field"]),
                concept("B", &[], &["id", "term_field"]),
                concept("C", &[], &["id", "c_field"]),
                concept("D", &[], &["id", "d_field"]),
            ],
            vec![],
            // 只有 A 的绑定是 approved+effective（进入 snapshot.semantics）。
            vec![semantic("A", "term_field", "Shared")],
            vec![],
            "",
            semantic_index,
        );
        let projection = ontology
            .project_graph(&query(GraphLens::Semantic, GraphMode::Overview, None))
            .expect("semantic projection");

        let terms: Vec<&GraphSemanticTermNode> = projection
            .nodes
            .iter()
            .filter_map(|node| match node {
                GraphNode::SemanticTerm(term) => Some(term),
                _ => None,
            })
            .collect();
        assert_eq!(terms.len(), 1, "只有显式 approved 绑定产生术语节点");
        assert_eq!(terms[0].id, "term:isahl.A:term_field");
        assert_eq!(terms[0].term, "Shared");
        assert_eq!(terms[0].definition.as_deref(), Some("共享定义"));
        assert_eq!(
            terms[0].aliases,
            vec![
                "Alternative",
                "Shared",
                "shared-alias",
                "共享别名",
                "替代同义"
            ]
        );
        assert_eq!(terms[0].sources[0].plane, GraphSourcePlane::Approved);

        // 同术语名称但无绑定的概念不产生任何边；pending/rejected 不进入图。
        assert!(!projection
            .nodes
            .iter()
            .any(|node| matches!(node, GraphNode::Collection(node) if node.table == "isahl.B")));
        assert!(!projection
            .nodes
            .iter()
            .any(|node| node_id(node).contains("c_field") || node_id(node).contains("d_field")));
        assert!(projection.edges.iter().all(|edge| {
            edge.kind == GraphEdgeKind::DefinedBy || edge.kind == GraphEdgeKind::IsA
        }));
        assert!(projection
            .edges
            .iter()
            .any(|edge| edge.kind == GraphEdgeKind::DefinedBy
                && edge.source == "field:isahl.A:term_field"
                && edge.target == "term:isahl.A:term_field"));
        assert!(!projection
            .edges
            .iter()
            .any(|edge| edge.source.contains("isahl.A") && edge.target.contains("isahl.B")));

        // 语义覆盖率分母 = 发布快照的全部声明字段（4 概念 × 2 字段），
        // 不是本次只投影出的 1 个绑定字段，也不是 1 条绑定。
        assert_eq!(projection.declared_fields, Some(8));
        assert_eq!(projection.semantic_bindings.len(), 1);
        let field_nodes = projection
            .nodes
            .iter()
            .filter(|node| matches!(node, GraphNode::Field(_)))
            .count();
        assert_eq!(field_nodes, 1);
        assert_ne!(projection.declared_fields, Some(field_nodes as u64));
    }

    #[test]
    fn semantic_overview_keeps_bound_inheritance_ancestors() {
        let semantic_index = "\
S\tchild\tcode\t子类型编码\tcatalog_existing\tChild\u{1e}子类型编码\u{1e}\t
";
        let ontology = ontology(
            vec![
                concept("root", &[], &["id"]),
                concept("mid", &["root"], &["id"]),
                concept("child", &["mid"], &["id", "code"]),
                concept("unrelated", &[], &["id"]),
            ],
            vec![],
            vec![semantic("child", "code", "Child")],
            vec![],
            "",
            semantic_index,
        );
        let projection = ontology
            .project_graph(&query(GraphLens::Semantic, GraphMode::Overview, None))
            .expect("semantic projection");

        // 绑定集合的祖先闭包必须可见，否则语义镜头看不到 is-a 骨架。
        for table in ["child", "mid", "root"] {
            assert!(
                projection
                    .nodes
                    .iter()
                    .any(|node| node_id(node) == format!("collection:isahl.{table}")),
                "语义镜头缺少绑定集合的祖先 {table}"
            );
        }
        assert!(!projection
            .nodes
            .iter()
            .any(|node| node_id(node) == "collection:isahl.unrelated"));
        for (child, parent) in [("child", "mid"), ("mid", "root")] {
            assert!(
                projection
                    .edges
                    .iter()
                    .any(|edge| edge.kind == GraphEdgeKind::IsA
                        && edge.id == format!("is-a:isahl.{child}->isahl.{parent}")),
                "语义镜头缺少 is-a {child} -> {parent}"
            );
        }
    }

    #[test]
    fn semantic_edge_budget_keeps_defined_by_edges() {
        const CHILDREN: usize = 200;
        let mut concepts = vec![concept("root", &[], &["id", "dk_scene"])];
        let mut semantics = Vec::new();
        for index in 0..CHILDREN {
            let table = format!("child_{index:03}");
            concepts.push(concept(&table, &["root"], &["id", "code", "dk_scene"]));
            semantics.push(semantic(&table, "code", &format!("Term{index}")));
        }
        let ontology = ontology(concepts, vec![], semantics, vec![json!("scene")], "", "");
        let mut request = query(GraphLens::Semantic, GraphMode::Overview, None);
        request.limit = Some(80);
        let projection = ontology
            .project_graph(&request)
            .expect("semantic projection");

        assert_eq!(projection.page.returned_edges, 320, "limit=80 → 320 边预算");
        assert!(projection.page.truncated);
        assert_eq!(
            projection
                .edges
                .iter()
                .filter(|edge| edge.kind == GraphEdgeKind::DefinedBy)
                .count(),
            CHILDREN,
            "语义镜头必须优先保住全部 defined-by，不得被 is-a/has-axis 挤掉"
        );
        assert_eq!(
            projection
                .edges
                .iter()
                .filter(|edge| edge.kind == GraphEdgeKind::HasAxis)
                .count(),
            0,
            "has-axis 不得占用语义镜头的语义边预算"
        );
    }

    #[test]
    fn mapping_edge_budget_keeps_reference_edges() {
        const CHILDREN: usize = 200;
        let mut concepts = vec![concept(
            "root",
            &[],
            &["id", "link", "dk_scene", "dk_factor", "dk_function"],
        )];
        for index in 0..CHILDREN {
            concepts.push(concept(
                &format!("child_{index:03}"),
                &["root"],
                &["id", "dk_scene", "dk_factor", "dk_function"],
            ));
        }
        let rel_index = "E\troot\tlink\tToOne\tForward\tchild_000\tfk_child\t-\t-\t-\t-\t-\tm2o\n";
        let ontology = ontology(
            concepts,
            vec![relation("root.link", "root", "child_000", "fk")],
            vec![],
            vec![json!("scene"), json!("factor"), json!("function")],
            rel_index,
            "",
        );
        let mut request = query(
            GraphLens::Mapping,
            GraphMode::Neighborhood,
            Some("collection:isahl.root"),
        );
        request.limit = Some(80);
        let projection = ontology
            .project_graph(&request)
            .expect("mapping projection");

        assert!(projection.page.truncated);
        let reference = projection
            .edges
            .iter()
            .find(|edge| edge.kind == GraphEdgeKind::Reference)
            .expect("映射镜头必须优先保留 reference 边");
        assert_eq!(reference.target, "collection:isahl.child_000");
        assert!(
            projection
                .edges
                .iter()
                .any(|edge| edge.kind == GraphEdgeKind::IsA),
            "reference 优先之外仍应保留可容纳的 is-a 边"
        );
    }

    #[test]
    fn published_graph_has_no_prefix_domains_or_hub_default() {
        let ontology = ontology(
            vec![
                concept(
                    "zc_id_object",
                    &[],
                    &["id", "dk_scene", "dk_factor", "dk_function"],
                ),
                concept("zc_id_agre-pricing", &["zc_id_object"], &["id"]),
                concept("zc_id_agre-tolerance", &["zc_id_object"], &["id"]),
                concept("zc_id_orde-order", &["zc_id_object"], &["id"]),
            ],
            vec![],
            vec![],
            vec![json!("scene"), json!("factor"), json!("function")],
            "",
            "",
        );
        let projection = ontology
            .project_graph(&GraphQuery::default())
            .expect("default projection");

        assert_eq!(projection.lens, GraphLens::Metadata);
        assert_eq!(projection.mode, GraphMode::Overview);
        assert!(projection.seed.is_none());
        assert!(projection.nodes.iter().all(|node| {
            !node_id(node).starts_with("domain:") && !node_id(node).starts_with("category:")
        }));
        assert!(!projection.edges.iter().any(|edge| {
            edge.kind == GraphEdgeKind::DefinedBy
                || edge
                    .label
                    .as_deref()
                    .is_some_and(|label| label.contains("Shared"))
        }));
        // 叶集合折叠：overview 只保留非叶集合，并按唯一叶计数，不按前缀推域。
        let root = projection
            .nodes
            .iter()
            .find_map(|node| match node {
                GraphNode::Collection(node) if node.id == "collection:isahl.zc_id_object" => {
                    Some(node)
                }
                _ => None,
            })
            .expect("non-leaf root");
        assert_eq!(root.table, "isahl.zc_id_object");
        assert_eq!(root.leaf_count, Some(3));
        assert!(!projection.nodes.iter().any(|node| matches!(
            node,
            GraphNode::Collection(node) if node.table.starts_with("isahl.zc_id_agre")
        )));
    }

    #[test]
    fn status_is_relation_not_coordinate_axis() {
        let rel_index = "\
E\tzc_id_thing\tstatus\tToMany\tJunction\tzc_id_status\t-\t-\tzc_id_lifecycle_r_status\tref_left\tref_right\t-\tm2n
";
        let ontology = ontology(
            vec![
                concept(
                    "zc_id_thing",
                    &[],
                    &["id", "status", "dk_scene", "dk_factor", "dk_function"],
                ),
                concept("zc_id_status", &[], &["id"]),
            ],
            vec![relation(
                "zc_id_thing.status",
                "zc_id_thing",
                "zc_id_status",
                "r",
            )],
            vec![],
            vec![json!("scene"), json!("factor"), json!("function")],
            rel_index,
            "",
        );
        let projection = ontology
            .project_graph(&query(
                GraphLens::Metadata,
                GraphMode::Neighborhood,
                Some("collection:isahl.zc_id_thing"),
            ))
            .expect("projection");

        let mut axes: Vec<String> = projection
            .nodes
            .iter()
            .filter_map(|node| match node {
                GraphNode::CoordinateAxis(axis) => Some(axis_node_id(axis.axis)),
                _ => None,
            })
            .collect();
        axes.sort();
        assert_eq!(axes, vec!["axis:factor", "axis:function", "axis:scene"]);
        assert!(!projection
            .nodes
            .iter()
            .any(|node| node_id(node) == "axis:status"));
        assert!(projection.nodes.iter().any(|node| matches!(
            node,
            GraphNode::Relation(relation)
                if relation.id == "relation:isahl.zc_id_thing:status"
                    && relation.name == "status"
                    && relation.mechanism == "r"
        )));
        // status 只作为关系出现；坐标能力边只指向三轴。
        assert!(projection
            .edges
            .iter()
            .filter(|edge| edge.kind == GraphEdgeKind::HasAxis)
            .all(|edge| {
                edge.target == "axis:scene"
                    || edge.target == "axis:factor"
                    || edge.target == "axis:function"
            }));
    }

    /// 每页边必须端点闭合：两端都出现在同一页节点集；halo 缺失会立即失败。
    fn assert_edges_closed(projection: &GraphProjection) {
        let ids: HashSet<&str> = projection.nodes.iter().map(node_id).collect();
        assert_eq!(
            projection.page.returned_nodes,
            projection.nodes.len(),
            "returned_nodes 必须等于本页节点数"
        );
        for edge in &projection.edges {
            assert!(
                ids.contains(edge.source.as_str()),
                "边 {} 的 source {} 不在本页节点集",
                edge.id,
                edge.source
            );
            assert!(
                ids.contains(edge.target.as_str()),
                "边 {} 的 target {} 不在本页节点集",
                edge.id,
                edge.target
            );
        }
    }

    #[test]
    fn edge_only_continuation_keeps_emitting_edges() {
        let rel_index = "\
E\tA\tr1\tToOne\tForward\tB\tr1\t-\t-\t-\t-\t-\tm2o
E\tA\tr2\tToOne\tForward\tB\tr2\t-\t-\t-\t-\t-\tm2o
";
        let ontology = ontology(
            vec![
                concept("A", &[], &["id", "r1", "r2"]),
                concept("B", &[], &["id"]),
            ],
            vec![
                relation("A.r1", "A", "B", "fk"),
                relation("A.r2", "A", "B", "fk"),
            ],
            vec![],
            vec![],
            rel_index,
            "",
        );
        let seed = "collection:isahl.A";
        let full = ontology
            .project_graph(&query(
                GraphLens::Metadata,
                GraphMode::Neighborhood,
                Some(seed),
            ))
            .expect("full projection");
        let full_edges: BTreeSet<String> = full.edges.iter().map(|edge| edge.id.clone()).collect();

        // limit=1 时节点页很小，但边预算仍为 4；续载必须覆盖全部边，不得因节点页
        // 变化而丢边或空转；每页边都必须在页内闭合（halo）。
        let mut cursor = None;
        let mut seen_edges: Vec<String> = Vec::new();
        let mut pages = 0usize;
        let mut max_page_nodes = 0usize;
        let mut continuation_edge_pages = 0usize;
        loop {
            let mut query = query(GraphLens::Metadata, GraphMode::Neighborhood, Some(seed));
            query.limit = Some(1);
            query.cursor = cursor.clone();
            let page = ontology.project_graph(&query).expect("page");
            pages += 1;
            assert_edges_closed(&page);
            if pages > 1 && !page.edges.is_empty() {
                continuation_edge_pages += 1;
            }
            max_page_nodes = max_page_nodes.max(page.nodes.len());
            seen_edges.extend(page.edges.iter().map(|edge| edge.id.clone()));
            cursor = page.page.next_cursor.clone();
            if cursor.is_none() {
                break;
            }
            assert!(pages < 12, "续载必须终止");
        }
        assert!(pages > 1, "边预算不足时必须续载");
        assert!(continuation_edge_pages > 0, "续载页必须继续携带未发出的边");
        assert!(
            max_page_nodes > 1,
            "边页必须通过 halo 带回端点节点（否则 closure 断言无从成立）"
        );
        let unique: BTreeSet<String> = seen_edges.iter().cloned().collect();
        assert_eq!(unique, full_edges, "分页边集合必须等于一次性查询的边集合");
        assert_eq!(unique.len(), seen_edges.len(), "续载不得重复边");
    }

    #[test]
    fn node_exhausted_pages_continue_edges_via_halo() {
        // 密集继承：c_i 继承 c0..c_{i-1}。overview 选中 10 个非叶集合（c0..c9），
        // c10 为叶被折叠；选中集合内的 is-a 边 = 1+2+…+9 = 45，E > 4N。
        let concepts: Vec<Value> = (0..=10)
            .map(|index| {
                let table = format!("c{index}");
                let parents: Vec<String> = (0..index).map(|parent| format!("c{parent}")).collect();
                let parent_refs: Vec<&str> = parents.iter().map(String::as_str).collect();
                concept(&table, &parent_refs, &["id"])
            })
            .collect();
        let ontology = ontology(concepts, vec![], vec![], vec![], "", "");

        let full = ontology
            .project_graph(&GraphQuery::default())
            .expect("one-shot projection");
        let full_edges: BTreeSet<String> = full.edges.iter().map(|edge| edge.id.clone()).collect();
        assert!(full_edges.len() > full.nodes.len() * 4, "夹具必须 E > 4N");

        let mut cursor = None;
        let mut pages = 0usize;
        let mut seen_nodes: HashSet<String> = HashSet::new();
        let mut seen_edges: Vec<String> = Vec::new();
        let mut halo_only_edge_pages = 0usize;
        let mut halo_only_page_with_cursor = false;
        loop {
            let request = GraphQuery {
                limit: Some(1),
                cursor: cursor.clone(),
                ..GraphQuery::default()
            };
            let page = ontology.project_graph(&request).expect("page");
            pages += 1;
            assert_edges_closed(&page);
            let fresh_nodes = page
                .nodes
                .iter()
                .filter(|node| !seen_nodes.contains(node_id(node)))
                .count();
            if fresh_nodes == 0 && !page.edges.is_empty() {
                halo_only_edge_pages += 1;
                if page.page.next_cursor.is_some() {
                    halo_only_page_with_cursor = true;
                }
            }
            seen_nodes.extend(page.nodes.iter().map(|node| node_id(node).to_owned()));
            seen_edges.extend(page.edges.iter().map(|edge| edge.id.clone()));
            cursor = page.page.next_cursor.clone();
            if cursor.is_none() {
                break;
            }
            assert!(pages < 30, "续载必须终止");
        }

        assert!(
            pages > 10,
            "边页数（12）必须超过节点页数（10）才能覆盖节点耗尽场景"
        );
        assert!(
            halo_only_edge_pages >= 1,
            "必须存在零新节点但携带边的续载页"
        );
        assert!(
            halo_only_page_with_cursor,
            "节点耗尽后仍有边时必须继续发出 next_cursor"
        );
        let unique: BTreeSet<String> = seen_edges.iter().cloned().collect();
        assert_eq!(unique, full_edges, "分页边并集必须等于一次性查询边集");
        assert_eq!(unique.len(), seen_edges.len(), "续载不得重复边");
    }

    #[test]
    fn absent_relation_target_becomes_unresolved() {
        let rel_index = "E\tA\tmissing\tToOne\tForward\tZ\tmissing\t-\t-\t-\t-\t-\tm2o\n";
        let ontology = ontology(
            vec![concept("A", &[], &["id", "missing"])],
            vec![relation("A.missing", "A", "Z", "fk")],
            vec![],
            vec![],
            rel_index,
            "",
        );
        let projection = ontology
            .project_graph(&query(
                GraphLens::Metadata,
                GraphMode::Neighborhood,
                Some("collection:isahl.A"),
            ))
            .expect("projection");

        let unresolved: Vec<&GraphUnresolvedNode> = projection
            .nodes
            .iter()
            .filter_map(|node| match node {
                GraphNode::Unresolved(node) => Some(node),
                _ => None,
            })
            .collect();
        assert_eq!(unresolved.len(), 1);
        assert_eq!(unresolved[0].id, "unresolved:isahl.Z");
        assert_eq!(unresolved[0].reason, "reference-target-not-declared");
        assert!(projection.edges.iter().any(|edge| {
            edge.kind == GraphEdgeKind::RelationRight && edge.target == "unresolved:isahl.Z"
        }));
        assert!(projection.nodes.iter().any(|node| matches!(
            node,
            GraphNode::Relation(relation) if relation.id == "relation:isahl.A:missing"
        )));
    }

    #[test]
    fn field_and_relation_seeds_pin_exact_nodes() {
        let rel_index = "E\tA\tterm\tToOne\tForward\tB\tterm\t-\t-\t-\t-\t-\tm2o\n";
        let ontology = ontology(
            vec![
                concept("A", &[], &["id", "term"]),
                concept("B", &[], &["id"]),
            ],
            vec![relation("A.term", "A", "B", "fk")],
            vec![],
            vec![],
            rel_index,
            "",
        );

        let field_page = ontology
            .project_graph(&query(
                GraphLens::Metadata,
                GraphMode::Neighborhood,
                Some("field:isahl.A:term"),
            ))
            .expect("field seed");
        assert_eq!(node_id(&field_page.nodes[0]), "field:isahl.A:term");

        let relation_page = ontology
            .project_graph(&query(
                GraphLens::Metadata,
                GraphMode::Neighborhood,
                Some("relation:isahl.A:term"),
            ))
            .expect("relation seed");
        assert_eq!(node_id(&relation_page.nodes[0]), "relation:isahl.A:term");

        // 不存在的字段/关系 seed 必须失败，不得静默退回集合。
        assert!(ontology
            .project_graph(&query(
                GraphLens::Metadata,
                GraphMode::Neighborhood,
                Some("field:isahl.A:nope"),
            ))
            .is_err());
        assert!(ontology
            .project_graph(&query(
                GraphLens::Metadata,
                GraphMode::Neighborhood,
                Some("relation:isahl.A:nope"),
            ))
            .is_err());
    }

    #[test]
    fn published_graph_freshness_tracks_artifact_versions() {
        let concepts = || {
            vec![
                concept("zc_id_object", &[], &["id"]),
                concept("zc_id_thing", &["zc_id_object"], &["id"]),
            ]
        };
        let freshness = |relation: &str, semantic: &str| {
            ontology(concepts(), vec![], vec![], vec![], relation, semantic)
                .project_graph(&GraphQuery::default())
                .expect("projection")
                .source_versions
                .freshness
        };
        let header = |version: &str| format!("# model_version: {version}\n");

        // 三件产物版本一致 → fresh。
        assert_eq!(
            freshness(&header("v0.0.1"), &header("v0.0.1")),
            GraphFreshness::Fresh
        );
        // 任一 index 版本缺失/不可解析 → unknown。
        assert_eq!(freshness("", ""), GraphFreshness::Unknown);
        assert_eq!(freshness("", &header("v0.0.1")), GraphFreshness::Unknown);
        assert_eq!(freshness(&header("v0.0.1"), ""), GraphFreshness::Unknown);
        // 任一 index 与 snapshot 版本不一致 → stale。
        assert_eq!(
            freshness(&header("v0.0.2"), &header("v0.0.2")),
            GraphFreshness::Stale
        );
        assert_eq!(
            freshness(&header("v0.0.2"), &header("v0.0.1")),
            GraphFreshness::Stale
        );
        assert_eq!(
            freshness(&header("v0.0.1"), &header("v0.0.2")),
            GraphFreshness::Stale
        );
    }
}
