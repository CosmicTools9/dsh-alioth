//! 交换契约图 — 从 `exchange-contract.schema.json` 派生节点/边。
//!
//! 单源：Rust `runtime_contract::exchange` → `exchange-schema` → JSON Schema。
//! 本模块只读 schema（不读 DB、不写表），为模型中心「交换视图」提供契约拓扑。
//! 图只表达 definition/属性/引用与少量字段名语义边，不承载实例 payload。

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 交换契约 schema 相对仓库根的路径（与 `check-exchange-contract-types.ts` 同源）。
pub const CONTRACT_SCHEMA_REL: &str =
    "Framework/backend/runtime-contract/schema/exchange-contract.schema.json";

const ROOTS: &[&str] = &[
    "ExchangeAct",
    "ExternalPackage",
    "BoundPackage",
    "ModelSnapshot",
];

/// 契约图节点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractGraphNode {
    /// definition 名（schema `$defs` key）。
    pub key: String,
    /// 展示标签（当前 = definition 名）。
    pub label: String,
    /// 视觉域：act / external / bound / binding / gap / model / provenance / shared。
    pub domain: String,
    /// 节点色（hex）。
    pub color: String,
    /// 角标短文本。
    pub badge: String,
    /// schema definition 描述。
    pub description: Option<String>,
    /// definition 属性摘要。
    pub properties: Vec<ContractGraphProperty>,
}

/// definition 的一个属性。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractGraphProperty {
    /// 属性名。
    pub name: String,
    /// 解析后的类型标签（`$ref` 取末段；数组加 `[]`；联合用 ` | `）。
    pub type_label: String,
    /// 是否 required。
    pub required: bool,
}

/// 契约图边。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractGraphEdge {
    /// 稳定边 id。
    pub id: String,
    /// 源 definition。
    pub source: String,
    /// 目标 definition。
    pub target: String,
    /// 边类型：lineage / record / binding / target / gap / model / provenance / field。
    pub kind: String,
    /// 属性名或语义标签。
    pub label: String,
}

/// 契约图。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractGraph {
    /// 根 definition。
    pub roots: Vec<String>,
    /// 节点（按 key 码元序）。
    pub nodes: Vec<ContractGraphNode>,
    /// 边（按 id 码元序）。
    pub edges: Vec<ContractGraphEdge>,
}

/// 从仓库根读取 schema 并构建契约图。
pub fn contract_graph(root: &Path) -> Result<ContractGraph, String> {
    let path = root.join(CONTRACT_SCHEMA_REL);
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("读取交换契约 schema 失败（{}）: {error}", path.display()))?;
    let doc: Value = serde_json::from_str(&text)
        .map_err(|error| format!("解析交换契约 schema 失败（{}）: {error}", path.display()))?;
    let defs = doc
        .get("contract")
        .and_then(|contract| contract.get("$defs"))
        .and_then(Value::as_object)
        .ok_or_else(|| "交换契约 schema 缺 contract.$defs".to_string())?;

    let mut reachable: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = ROOTS.iter().map(|root| (*root).to_string()).collect();
    while let Some(name) = queue.pop_front() {
        if !reachable.insert(name.clone()) {
            continue;
        }
        let Some(def) = defs.get(&name) else {
            continue;
        };
        let mut refs = BTreeSet::new();
        collect_refs(def, &mut refs);
        for target in refs {
            if target != name && defs.contains_key(&target) {
                queue.push_back(target);
            }
        }
    }

    let nodes: Vec<ContractGraphNode> = reachable
        .iter()
        .filter_map(|name| defs.get(name).map(|def| node(name, def)))
        .collect();

    let mut edge_set: BTreeSet<(String, String, String, String)> = BTreeSet::new();
    for name in &reachable {
        let Some(def) = defs.get(name) else {
            continue;
        };
        if let Some(properties) = def.get("properties").and_then(Value::as_object) {
            for (property, schema) in properties {
                let mut refs = BTreeSet::new();
                collect_refs(schema, &mut refs);
                for target in refs {
                    if reachable.contains(&target) {
                        push_edge(&mut edge_set, name, &target, edge_kind(property), property);
                    }
                }
            }
        }
        // `ExternalRecord` / `BoundRecord` 是 anyOf 联合（无 properties）：
        // 显式给 union → variant 边，否则 UI 看不到记录类型的分叉。
        for key in ["anyOf", "oneOf"] {
            if let Some(Value::Array(items)) = def.get(key) {
                for item in items {
                    if let Some(target) = ref_name(item) {
                        if reachable.contains(&target) {
                            let kind = if name == "ExternalRecord" || name == "BoundRecord" {
                                "record"
                            } else {
                                "field"
                            };
                            push_edge(&mut edge_set, name, &target, kind, "variant");
                        }
                    }
                }
            }
        }
    }

    // 字段名语义边：schema 只声明 string，契约含义由规约给出。
    add_semantic_edges(&mut edge_set, &reachable, defs);

    let edges: Vec<ContractGraphEdge> = edge_set
        .into_iter()
        .map(|(source, target, kind, label)| ContractGraphEdge {
            id: format!("{source}.{label}->{target}"),
            source,
            target,
            kind,
            label,
        })
        .collect();

    Ok(ContractGraph {
        roots: ROOTS.iter().map(|root| (*root).to_string()).collect(),
        nodes,
        edges,
    })
}

fn add_semantic_edges(
    edges: &mut BTreeSet<(String, String, String, String)>,
    reachable: &BTreeSet<String>,
    defs: &serde_json::Map<String, Value>,
) {
    let has = |name: &str| reachable.contains(name) && defs.contains_key(name);
    for source in [
        "ExchangeAct",
        "ExternalPackage",
        "BoundPackage",
        "BusinessRecord",
        "KnowledgeUnit",
    ] {
        if !has(source) {
            continue;
        }
        let Some(properties) = defs
            .get(source)
            .and_then(|def| def.get("properties"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        for (property, target) in [
            ("observed_package_id", "ExternalPackage"),
            ("bound_package_id", "BoundPackage"),
            ("projected_package_id", "ExternalPackage"),
        ] {
            if properties.contains_key(property) && has(target) {
                push_edge(edges, source, target, "lineage", property);
            }
        }
    }
    if has("BoundPackage") && has("ModelSnapshot") {
        push_edge(
            edges,
            "BoundPackage",
            "ModelSnapshot",
            "model",
            "model_version",
        );
    }
    if has("ModelRef") && has("SnapshotConcept") {
        push_edge(edges, "ModelRef", "SnapshotConcept", "model", "collection");
    }
    if has("ModelRef") && has("SnapshotField") {
        push_edge(edges, "ModelRef", "SnapshotField", "field", "field");
    }
}

fn push_edge(
    edges: &mut BTreeSet<(String, String, String, String)>,
    source: &str,
    target: &str,
    kind: &str,
    label: &str,
) {
    edges.insert((
        source.to_string(),
        target.to_string(),
        kind.to_string(),
        label.to_string(),
    ));
}

fn node(name: &str, def: &Value) -> ContractGraphNode {
    let (domain, color, badge) = classify(name);
    let description = def
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let required: BTreeSet<&str> = def
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let properties = def
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| {
            properties
                .iter()
                .map(|(property, schema)| ContractGraphProperty {
                    name: property.clone(),
                    type_label: type_label(schema),
                    required: required.contains(property.as_str()),
                })
                .collect()
        })
        .unwrap_or_default();
    ContractGraphNode {
        key: name.to_string(),
        label: name.to_string(),
        domain: domain.to_string(),
        color: color.to_string(),
        badge: badge.to_string(),
        description,
        properties,
    }
}

fn classify(name: &str) -> (&'static str, &'static str, &'static str) {
    match name {
        "ExchangeAct" => ("act", "#16a34a", "act"),
        "ExternalPackage" | "ExternalRecord" | "ProviderRecord" | "Document"
        | "KnowledgeCandidate" => ("external", "#2563eb", "ext"),
        "BoundPackage" | "BoundRecord" | "BusinessRecord" | "KnowledgeUnit" => {
            ("bound", "#7c3aed", "bound")
        }
        "SemanticBinding" | "FieldBinding" | "RelationBinding" | "ModelRef" | "Coordinates"
        | "TypedValue" | "RelationMechanism" => ("binding", "#f59e0b", "bind"),
        "MappingGap" | "MappingGapReason" => ("gap", "#dc2626", "gap"),
        "ModelSnapshot" | "SnapshotConcept" | "SnapshotField" | "SnapshotRelation"
        | "SnapshotSemantic" | "CoordinateAxis" => ("model", "#64748b", "model"),
        "Producer" | "SourceRef" | "Evidence" | "ExchangeProvenance" | "SourceGrade" | "RawRef"
        | "DocumentLocator" | "RevisionRef" => ("provenance", "#0891b2", "prov"),
        _ => ("shared", "#94a3b8", "shared"),
    }
}

fn edge_kind(property: &str) -> &'static str {
    if property == "records" {
        "record"
    } else if property == "binding" {
        "binding"
    } else if property == "targets" || property == "target" {
        "target"
    } else if property == "gaps" || property == "gap" {
        "gap"
    } else if property.ends_with("_package_id") {
        "lineage"
    } else if matches!(
        property,
        "producer" | "consumer" | "extractor" | "evidence" | "source" | "raw_ref" | "provenance"
    ) {
        "provenance"
    } else if matches!(
        property,
        "concepts" | "relations" | "semantics" | "dimensions" | "parents"
    ) {
        "model"
    } else {
        "field"
    }
}

fn type_label(schema: &Value) -> String {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return reference
            .rsplit('/')
            .next()
            .unwrap_or(reference)
            .to_string();
    }
    if let Some(Value::String(kind)) = schema.get("type") {
        if kind == "array" {
            if let Some(items) = schema.get("items") {
                return format!("{}[]", type_label(items));
            }
        }
        if let Some(format) = schema.get("format").and_then(Value::as_str) {
            return format!("{kind}({format})");
        }
        return kind.clone();
    }
    if let Some(Value::Array(kinds)) = schema.get("type") {
        let labels: Vec<String> = kinds
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if !labels.is_empty() {
            return labels.join(" | ");
        }
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(items)) = schema.get(key) {
            let labels: Vec<String> = items.iter().map(type_label).collect();
            if !labels.is_empty() {
                return labels.join(" | ");
            }
        }
    }
    if let Some(Value::String(kind)) = schema
        .get("additionalProperties")
        .and_then(|value| value.get("type").or_else(|| value.get("$ref")))
    {
        return format!("map<{kind}>");
    }
    "unknown".to_string()
}

fn ref_name(schema: &Value) -> Option<String> {
    schema.get("$ref").and_then(Value::as_str).map(|reference| {
        reference
            .rsplit('/')
            .next()
            .unwrap_or(reference)
            .to_string()
    })
}

fn collect_refs(schema: &Value, out: &mut BTreeSet<String>) {
    match schema {
        Value::Object(map) => {
            if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
                out.insert(
                    reference
                        .rsplit('/')
                        .next()
                        .unwrap_or(reference)
                        .to_string(),
                );
            }
            for value in map.values() {
                collect_refs(value, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_refs(item, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph() -> ContractGraph {
        contract_graph(&crate::default_root()).expect("contract graph")
    }

    fn edge(graph: &ContractGraph, source: &str, target: &str, kind: &str) -> bool {
        graph
            .edges
            .iter()
            .any(|edge| edge.source == source && edge.target == target && edge.kind == kind)
    }

    #[test]
    fn contract_graph_contains_act_package_binding_and_gap() {
        let graph = graph();
        for key in [
            "ExchangeAct",
            "ExternalPackage",
            "BoundPackage",
            "BoundRecord",
            "SemanticBinding",
            "MappingGap",
            "ModelRef",
            "ModelSnapshot",
        ] {
            assert!(
                graph.nodes.iter().any(|node| node.key == key),
                "missing node {key}"
            );
        }
        let act = graph
            .nodes
            .iter()
            .find(|node| node.key == "ExchangeAct")
            .expect("act node");
        assert_eq!(act.domain, "act");
        let gap = graph
            .nodes
            .iter()
            .find(|node| node.key == "MappingGap")
            .expect("gap node");
        assert_eq!(gap.domain, "gap");
        assert_eq!(gap.color, "#dc2626");
    }

    #[test]
    fn contract_graph_edges_cover_lineage_binding_and_gap() {
        let graph = graph();
        assert!(edge(&graph, "ExchangeAct", "ExternalPackage", "lineage"));
        assert!(edge(&graph, "ExchangeAct", "BoundPackage", "lineage"));
        assert!(edge(&graph, "ExternalPackage", "ExternalRecord", "record"));
        assert!(edge(&graph, "BoundPackage", "BoundRecord", "record"));
        assert!(edge(&graph, "BoundRecord", "BusinessRecord", "record"));
        assert!(edge(&graph, "BusinessRecord", "SemanticBinding", "binding"));
        assert!(edge(&graph, "SemanticBinding", "MappingGap", "gap"));
        assert!(edge(&graph, "BoundPackage", "ModelSnapshot", "model"));
        assert!(edge(&graph, "ModelRef", "SnapshotConcept", "model"));
    }

    #[test]
    fn contract_graph_is_deterministic() {
        assert_eq!(graph(), graph());
    }
}
