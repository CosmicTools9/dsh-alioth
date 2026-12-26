//! 交换本体语义包导出器 — 从已发布静态投影生成 JSON-LD / Turtle。
//!
//! 语义包只消费 `ExchangeOntology` 已加载的同一组产物；不读取 `isahl_meta`，
//! 不改变快照格式，也不把关系当作概念定义。schema 正本：
//! `schema/semantic-packet.schema.json` + `schema/semantic-packet.shacl.ttl`。

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{ExchangeOntology, SemanticView};

pub const PACKET_VERSION: &str = "1.0.0";
pub const VALIDATOR_ID: &str = "alioth-semantic-packet-shacl-subset/1.0.0";
pub const CONTEXT_URL: &str =
    "https://alioth.isahl.com/ontology/schema/semantic-packet.context.jsonld";
pub const BASE_IRI_PREFIX: &str = "https://alioth.isahl.com/ontology/model/";

const SNAPSHOT_REL: &str = "Framework/backend/runtime-contract/exchange-model-snapshot.json";
const RELATION_INDEX_REL: &str = "Framework/backend/crud/relation-index.tsv";
const SEMANTIC_INDEX_REL: &str = "Framework/backend/crud/semantic-index.tsv";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SemanticPacket {
    #[serde(rename = "@context")]
    pub context: Value,
    #[serde(rename = "@id")]
    pub id: String,
    #[serde(rename = "@type")]
    pub kind: String,
    pub packet_version: String,
    pub model_version: String,
    pub base_iri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packet_id: Option<String>,
    pub provenance: Provenance,
    pub concepts: Vec<Concept>,
    pub relations: Vec<Relation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Provenance {
    pub snapshot: String,
    pub relation_index: String,
    pub semantic_index: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Concept {
    #[serde(rename = "@id")]
    pub id: String,
    #[serde(rename = "@type")]
    pub kind: String,
    pub table: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub parents: Vec<String>,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Field {
    #[serde(rename = "@type")]
    pub kind: String,
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub semantics: Vec<SemanticAnnotation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SemanticAnnotation {
    #[serde(rename = "@type")]
    pub kind: String,
    pub term: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    pub synonyms: Vec<String>,
    pub enums: Vec<EnumValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnumValue {
    #[serde(rename = "@type")]
    pub kind: String,
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Relation {
    #[serde(rename = "@id")]
    pub id: String,
    #[serde(rename = "@type")]
    pub kind: String,
    pub name: String,
    pub source: String,
    pub target: String,
    pub predicate: String,
    pub mechanism: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cardinality: Option<String>,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub junction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub junction_left_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub junction_right_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationViolation {
    pub path: String,
    pub constraint: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticPacketValidation {
    pub valid: bool,
    pub validator: String,
    pub violations: Vec<ValidationViolation>,
}

/// 校验 JSON-LD 语义包。约束与 `semantic-packet.shacl.ttl` 对齐（SHACL Core 子集）：
/// required/minCount、closed properties、datatype、hasValue、in、IRI 引用。
pub fn validate_semantic_packet_json(input: &str) -> SemanticPacketValidation {
    let value: Value = match serde_json::from_str(input) {
        Ok(value) => value,
        Err(error) => {
            let mut report = SemanticPacketValidation::empty();
            report.push("$", "json-parse", &format!("JSON 解析失败: {error}"));
            return report;
        }
    };
    validate_semantic_packet_value(value)
}

pub fn validate_semantic_packet_value(value: Value) -> SemanticPacketValidation {
    let mut report = SemanticPacketValidation::empty();
    let packet: SemanticPacket = match serde_json::from_value(value) {
        Ok(packet) => packet,
        Err(error) => {
            let message = error.to_string();
            let constraint = if message.contains("unknown field") {
                "sh:closed"
            } else if message.contains("missing field") {
                "sh:minCount"
            } else {
                "sh:datatype"
            };
            report.push("$", constraint, &message);
            return report;
        }
    };
    validate_packet(&packet, &mut report);
    report.valid = report.violations.is_empty();
    report
}

impl SemanticPacketValidation {
    fn empty() -> Self {
        Self {
            valid: false,
            validator: VALIDATOR_ID.to_string(),
            violations: Vec::new(),
        }
    }

    fn push(&mut self, path: &str, constraint: &str, message: &str) {
        self.violations.push(ValidationViolation {
            path: path.to_string(),
            constraint: constraint.to_string(),
            message: message.to_string(),
        });
    }
}

fn validate_packet(packet: &SemanticPacket, report: &mut SemanticPacketValidation) {
    if packet.context.is_null() {
        report.push("$.@context", "sh:minCount", "缺少 @context");
    } else if context_base(&packet.context) != Some(packet.base_iri.as_str()) {
        report.push(
            "$.@context",
            "sh:hasValue",
            "@context MUST 内联 @base 且等于 baseIri",
        );
    }
    check_iri(report, "$.@id", &packet.id);
    if packet.kind != "alioth:SemanticPacket" {
        report.push(
            "$.@type",
            "sh:hasValue",
            "语义包 @type MUST 为 alioth:SemanticPacket",
        );
    }
    if !semver(&packet.packet_version) {
        report.push(
            "$.packetVersion",
            "sh:pattern",
            "packetVersion 必须为 x.y.z",
        );
    }
    nonempty(
        report,
        "$.modelVersion",
        &packet.model_version,
        "sh:minCount",
    );
    if packet.base_iri.trim().is_empty() {
        report.push("$.baseIri", "sh:minCount", "值不能为空");
    } else {
        let expected = format!("{BASE_IRI_PREFIX}{}/", packet.model_version);
        if packet.base_iri != expected {
            report.push(
                "$.baseIri",
                "sh:hasValue",
                "baseIri MUST 等于 `<BASE_IRI_PREFIX><modelVersion>/`",
            );
        }
        if !is_iri_reference(&packet.base_iri) {
            report.push("$.baseIri", "sh:nodeKind", "baseIri MUST 为 IRI");
        }
    }
    if let Some(packet_id) = &packet.packet_id {
        if !packet_id.starts_with("sha256:")
            || packet_id.len() != "sha256:".len() + 64
            || !packet_id["sha256:".len()..]
                .chars()
                .all(|ch| ch.is_ascii_hexdigit())
        {
            report.push(
                "$.packetId",
                "sh:pattern",
                "packetId MUST 为 sha256:<64 hex>",
            );
        }
    }
    nonempty(
        report,
        "$.provenance.snapshot",
        &packet.provenance.snapshot,
        "sh:minCount",
    );
    nonempty(
        report,
        "$.provenance.relationIndex",
        &packet.provenance.relation_index,
        "sh:minCount",
    );
    nonempty(
        report,
        "$.provenance.semanticIndex",
        &packet.provenance.semantic_index,
        "sh:minCount",
    );
    if packet.concepts.is_empty() {
        report.push("$.concepts", "sh:minCount", "至少需要一个概念");
    }

    for (index, concept) in packet.concepts.iter().enumerate() {
        let path = format!("$.concepts[{index}]");
        if concept.kind != "alioth:Concept" {
            report.push(&format!("{path}.@type"), "sh:hasValue", "概念 @type 非法");
        }
        check_iri(report, &format!("{path}.@id"), &concept.id);
        nonempty(
            report,
            &format!("{path}.table"),
            &concept.table,
            "sh:minCount",
        );
        nonempty(
            report,
            &format!("{path}.label"),
            &concept.label,
            "sh:minCount",
        );
        for (parent_index, parent) in concept.parents.iter().enumerate() {
            check_iri(report, &format!("{path}.parents[{parent_index}]"), parent);
        }
        for (field_index, field) in concept.fields.iter().enumerate() {
            let field_path = format!("{path}.fields[{field_index}]");
            if field.kind != "alioth:Field" {
                report.push(
                    &format!("{field_path}.@type"),
                    "sh:hasValue",
                    "字段 @type 非法",
                );
            }
            nonempty(
                report,
                &format!("{field_path}.name"),
                &field.name,
                "sh:minCount",
            );
            nonempty(
                report,
                &format!("{field_path}.dataType"),
                &field.data_type,
                "sh:minCount",
            );
            for (semantic_index, semantic) in field.semantics.iter().enumerate() {
                let semantic_path = format!("{field_path}.semantics[{semantic_index}]");
                if semantic.kind != "alioth:SemanticAnnotation" {
                    report.push(
                        &format!("{semantic_path}.@type"),
                        "sh:hasValue",
                        "语义标注 @type 非法",
                    );
                }
                nonempty(
                    report,
                    &format!("{semantic_path}.term"),
                    &semantic.term,
                    "sh:minCount",
                );
                for (enum_index, value) in semantic.enums.iter().enumerate() {
                    let enum_path = format!("{semantic_path}.enums[{enum_index}]");
                    if value.kind != "alioth:EnumValue" {
                        report.push(
                            &format!("{enum_path}.@type"),
                            "sh:hasValue",
                            "枚举 @type 非法",
                        );
                    }
                    nonempty(
                        report,
                        &format!("{enum_path}.code"),
                        &value.code,
                        "sh:minCount",
                    );
                }
            }
        }
    }

    for (index, relation) in packet.relations.iter().enumerate() {
        let path = format!("$.relations[{index}]");
        if relation.kind != "alioth:Relation" {
            report.push(&format!("{path}.@type"), "sh:hasValue", "关系 @type 非法");
        }
        check_iri(report, &format!("{path}.@id"), &relation.id);
        nonempty(
            report,
            &format!("{path}.name"),
            &relation.name,
            "sh:minCount",
        );
        check_iri(report, &format!("{path}.source"), &relation.source);
        check_iri(report, &format!("{path}.target"), &relation.target);
        nonempty(
            report,
            &format!("{path}.predicate"),
            &relation.predicate,
            "sh:minCount",
        );
        if !matches!(relation.mechanism.as_str(), "fk" | "r" | "rr") {
            report.push(
                &format!("{path}.mechanism"),
                "sh:in",
                "mechanism MUST 为 fk/r/rr",
            );
        }
        if relation.role != "structural" {
            report.push(
                &format!("{path}.role"),
                "sh:hasValue",
                "relation.role MUST 为 structural",
            );
        }
    }
}

fn nonempty(report: &mut SemanticPacketValidation, path: &str, value: &str, constraint: &str) {
    if value.trim().is_empty() {
        report.push(path, constraint, "值不能为空");
    }
}

/// JSON-LD IRI 引用（允许相对引用，拒绝空白/控制字符与 IRI 非法定界字符）。
fn is_iri_reference(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && !value.chars().any(|ch| {
            ch.is_whitespace()
                || ch.is_control()
                || matches!(ch, '<' | '>' | '"' | '{' | '}' | '|' | '\\' | '^' | '`')
        })
}

fn check_iri(report: &mut SemanticPacketValidation, path: &str, value: &str) {
    if value.trim().is_empty() {
        report.push(path, "sh:minCount", "值不能为空");
    } else if !is_iri_reference(value) {
        report.push(path, "sh:nodeKind", "值 MUST 为 IRI 引用");
    }
}

fn context_base(value: &Value) -> Option<&str> {
    match value {
        Value::Object(map) => map.get("@base").and_then(Value::as_str),
        Value::Array(items) => items.iter().find_map(context_base),
        _ => None,
    }
}

fn semver(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 3 && parts.iter().all(|part| part.parse::<u64>().is_ok())
}

impl SemanticPacket {
    /// JSON-LD 序列化（与 schema/context 对齐）。
    pub fn to_jsonld(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|error| format!("JSON-LD 序列化失败: {error}"))
    }

    /// Turtle 序列化；与 JSON-LD 使用同一批 IRI 与谓词。
    pub fn to_turtle(&self) -> String {
        let mut out = String::new();
        out.push_str("@prefix alioth: <https://alioth.isahl.com/ontology/vocab#> .\n");
        out.push_str("@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n");
        out.push_str("@prefix skos: <http://www.w3.org/2004/02/skos/core#> .\n");
        out.push_str("@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n");
        out.push_str(&format!("@base <{}> .\n\n", self.base_iri));

        let mut packet_props = vec![
            "a alioth:SemanticPacket".to_string(),
            format!("alioth:packetVersion {}", literal(&self.packet_version)),
            format!("alioth:modelVersion {}", literal(&self.model_version)),
            format!("alioth:baseIri {}", literal(&self.base_iri)),
        ];
        if let Some(packet_id) = &self.packet_id {
            packet_props.push(format!("alioth:packetId {}", literal(packet_id)));
        }
        packet_props.push(format!(
            "alioth:provenance [\n        alioth:snapshot {} ;\n        alioth:relationIndex {} ;\n        alioth:semanticIndex {}\n    ]",
            literal(&self.provenance.snapshot),
            literal(&self.provenance.relation_index),
            literal(&self.provenance.semantic_index)
        ));
        if !self.concepts.is_empty() {
            packet_props.push(format!(
                "alioth:concept {}",
                self.concepts
                    .iter()
                    .map(|concept| iri(&concept.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !self.relations.is_empty() {
            packet_props.push(format!(
                "alioth:relation {}",
                self.relations
                    .iter()
                    .map(|relation| iri(&relation.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        out.push_str(&format!("<packet> {} .\n\n", packet_props.join(" ;\n    ")));

        for concept in &self.concepts {
            let mut props = vec![
                "a alioth:Concept".to_string(),
                format!("alioth:table {}", literal(&concept.table)),
                format!("skos:prefLabel {}", literal(&concept.label)),
            ];
            if let Some(definition) = &concept.definition {
                props.push(format!("skos:definition {}", literal(definition)));
            }
            if let Some(category) = &concept.category {
                props.push(format!("alioth:category {}", literal(category)));
            }
            if !concept.parents.is_empty() {
                props.push(format!(
                    "rdfs:subClassOf {}",
                    concept
                        .parents
                        .iter()
                        .map(|parent| iri(parent))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            for field in &concept.fields {
                props.push(format!("alioth:field {}", field_turtle(field)));
            }
            out.push_str(&format!(
                "{} {} .\n\n",
                iri(&concept.id),
                props.join(" ;\n    ")
            ));
        }

        for relation in &self.relations {
            let mut props = vec![
                "a alioth:Relation".to_string(),
                format!("alioth:name {}", literal(&relation.name)),
                format!("alioth:source {}", iri(&relation.source)),
                format!("alioth:target {}", iri(&relation.target)),
                format!("alioth:predicate {}", literal(&relation.predicate)),
                format!("alioth:mechanism {}", literal(&relation.mechanism)),
                format!("alioth:role {}", literal(&relation.role)),
            ];
            if let Some(cardinality) = &relation.cardinality {
                props.push(format!("alioth:cardinality {}", literal(cardinality)));
            }
            if let Some(junction) = &relation.junction {
                props.push(format!("alioth:junction {}", literal(junction)));
            }
            if let Some(value) = &relation.local_key {
                props.push(format!("alioth:localKey {}", literal(value)));
            }
            if let Some(value) = &relation.target_key {
                props.push(format!("alioth:targetKey {}", literal(value)));
            }
            if let Some(value) = &relation.junction_left_key {
                props.push(format!("alioth:junctionLeftKey {}", literal(value)));
            }
            if let Some(value) = &relation.junction_right_key {
                props.push(format!("alioth:junctionRightKey {}", literal(value)));
            }
            out.push_str(&format!(
                "{} {} .\n\n",
                iri(&relation.id),
                props.join(" ;\n    ")
            ));
        }
        out
    }
}

impl ExchangeOntology {
    /// 生成语义包。`limit` 仅用于冒烟/预览（按概念表名序截断，关系只保留两端都在包内的）。
    pub fn semantic_packet(&self, limit: Option<usize>) -> SemanticPacket {
        let model_version = self.snapshot.model_version.clone();
        let base_iri = format!("{BASE_IRI_PREFIX}{model_version}/");
        let limit = limit.filter(|value| *value > 0);
        let concepts: Vec<&runtime_contract::exchange::SnapshotConcept> = match limit {
            Some(limit) => self.snapshot.concepts.iter().take(limit).collect(),
            None => self.snapshot.concepts.iter().collect(),
        };
        let selected: HashSet<&str> = concepts
            .iter()
            .map(|concept| concept.table.as_str())
            .collect();

        let concept_views: Vec<Concept> = concepts
            .iter()
            .map(|concept| {
                let mut semantics_by_field: HashMap<String, Vec<SemanticAnnotation>> =
                    HashMap::new();
                if let Some(indices) = self.semantics_by_collection.get(&concept.table) {
                    for idx in indices {
                        let view = self.semantic_view(*idx);
                        let annotations = semantic_annotations(&view);
                        if !annotations.is_empty() {
                            semantics_by_field
                                .entry(view.field)
                                .or_default()
                                .extend(annotations);
                        }
                    }
                }
                let fields = concept
                    .fields
                    .iter()
                    .map(|field| Field {
                        kind: "alioth:Field".to_string(),
                        name: field.name.clone(),
                        data_type: field.data_type.clone(),
                        nullable: field.nullable,
                        semantics: semantics_by_field.remove(&field.name).unwrap_or_default(),
                    })
                    .collect();
                Concept {
                    id: concept_id(&concept.table),
                    kind: "alioth:Concept".to_string(),
                    table: concept.table.clone(),
                    label: if concept.name.trim().is_empty() {
                        concept.table.clone()
                    } else {
                        concept.name.clone()
                    },
                    definition: None,
                    category: None,
                    parents: concept
                        .parents
                        .iter()
                        .map(|parent| concept_id(parent))
                        .collect(),
                    fields,
                }
            })
            .collect();

        let mut used_relation_ids: HashSet<String> = HashSet::new();
        let relations = self
            .snapshot
            .relations
            .iter()
            .enumerate()
            .filter(|(_, relation)| {
                selected.contains(relation.from.collection.as_str())
                    && selected.contains(relation.to.collection.as_str())
            })
            .map(|(idx, relation)| {
                let view = self.relation_view(idx);
                let mut id = format!("relation/{}", iri_segment(&view.name));
                if !used_relation_ids.insert(id.clone()) {
                    id = format!("{id}-{idx}");
                    used_relation_ids.insert(id.clone());
                }
                Relation {
                    id,
                    kind: "alioth:Relation".to_string(),
                    name: view.name,
                    source: concept_id(&relation.from.collection),
                    target: concept_id(&relation.to.collection),
                    predicate: view.relation,
                    mechanism: view.mechanism,
                    cardinality: non_empty(view.card),
                    role: "structural".to_string(),
                    junction: view.junction_table,
                    local_key: non_empty(view.local_key),
                    target_key: non_empty(view.target_key),
                    junction_left_key: view.junction_left_key,
                    junction_right_key: view.junction_right_key,
                }
            })
            .collect();

        SemanticPacket {
            context: json!([CONTEXT_URL, { "@base": base_iri.clone() }]),
            id: "packet".to_string(),
            kind: "alioth:SemanticPacket".to_string(),
            packet_version: PACKET_VERSION.to_string(),
            model_version,
            base_iri,
            packet_id: None,
            provenance: Provenance {
                snapshot: SNAPSHOT_REL.to_string(),
                relation_index: RELATION_INDEX_REL.to_string(),
                semantic_index: SEMANTIC_INDEX_REL.to_string(),
            },
            concepts: concept_views,
            relations,
        }
    }
}

fn semantic_annotations(view: &SemanticView) -> Vec<SemanticAnnotation> {
    let enums = view
        .enum_values
        .iter()
        .map(|value| EnumValue {
            kind: "alioth:EnumValue".to_string(),
            code: value.code.clone(),
            label: non_empty(value.label.clone()),
        })
        .collect::<Vec<_>>();
    if view.terms.is_empty() {
        return if view.term.trim().is_empty() {
            Vec::new()
        } else {
            vec![SemanticAnnotation {
                kind: "alioth:SemanticAnnotation".to_string(),
                term: view.term.clone(),
                definition: non_empty(view.description.clone()),
                synonyms: Vec::new(),
                enums,
            }]
        };
    }

    let mut annotations = Vec::new();
    let mut attached_enums = false;
    for term in &view.terms {
        annotations.push(SemanticAnnotation {
            kind: "alioth:SemanticAnnotation".to_string(),
            term: term.name.clone(),
            definition: non_empty(term.definition.clone()),
            synonyms: term.synonyms.clone(),
            enums: if attached_enums {
                Vec::new()
            } else {
                attached_enums = true;
                enums.clone()
            },
        });
    }
    if !view.term.trim().is_empty() && !view.terms.iter().any(|term| term.name == view.term) {
        annotations.push(SemanticAnnotation {
            kind: "alioth:SemanticAnnotation".to_string(),
            term: view.term.clone(),
            definition: non_empty(view.description.clone()),
            synonyms: Vec::new(),
            enums: if attached_enums { Vec::new() } else { enums },
        });
    }
    annotations
}

fn concept_id(table: &str) -> String {
    format!("concept/{}", iri_segment(table))
}

fn non_empty(value: String) -> Option<String> {
    if value.trim().is_empty() || value == "-" {
        None
    } else {
        Some(value)
    }
}

pub(super) fn iri_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn iri(value: &str) -> String {
    format!("<{value}>")
}

pub(super) fn literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn field_turtle(field: &Field) -> String {
    let mut props = vec![
        "a alioth:Field".to_string(),
        format!("alioth:name {}", literal(&field.name)),
        format!("alioth:dataType {}", literal(&field.data_type)),
        format!(
            "alioth:nullable {}",
            if field.nullable { "true" } else { "false" }
        ),
    ];
    for semantic in &field.semantics {
        props.push(format!(
            "alioth:semanticAnnotation {}",
            semantic_turtle(semantic)
        ));
    }
    format!("[\n        {} \n    ]", props.join(" ;\n        "))
}

fn semantic_turtle(semantic: &SemanticAnnotation) -> String {
    let mut props = vec![
        "a alioth:SemanticAnnotation".to_string(),
        format!("alioth:term {}", literal(&semantic.term)),
    ];
    if let Some(definition) = &semantic.definition {
        props.push(format!("skos:definition {}", literal(definition)));
    }
    if !semantic.synonyms.is_empty() {
        props.push(format!(
            "skos:altLabel {}",
            semantic
                .synonyms
                .iter()
                .map(|value| literal(value))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for value in &semantic.enums {
        let mut enum_props = vec![
            "a alioth:EnumValue".to_string(),
            format!("alioth:code {}", literal(&value.code)),
        ];
        if let Some(label) = &value.label {
            enum_props.push(format!("skos:prefLabel {}", literal(label)));
        }
        props.push(format!(
            "alioth:enumValue [\n            {} \n        ]",
            enum_props.join(" ;\n            ")
        ));
    }
    format!("[\n        {} \n    ]", props.join(" ;\n        "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_has_semantics_and_structural_relations() {
        let ontology =
            ExchangeOntology::load(&crate::default_root()).expect("load exchange ontology");
        let packet = ontology.semantic_packet(Some(300));
        assert_eq!(packet.kind, "alioth:SemanticPacket");
        assert!(!packet.concepts.is_empty());
        assert!(packet
            .concepts
            .iter()
            .flat_map(|concept| &concept.fields)
            .any(|field| !field.semantics.is_empty()));
        assert!(packet
            .relations
            .iter()
            .all(|relation| relation.role == "structural"));
        assert!(packet
            .relations
            .iter()
            .all(|relation| relation.mechanism == "fk"
                || relation.mechanism == "r"
                || relation.mechanism == "rr"));
    }

    #[test]
    fn validator_accepts_exported_packet() {
        let ontology =
            ExchangeOntology::load(&crate::default_root()).expect("load exchange ontology");
        let packet = ontology.semantic_packet(Some(300));
        let json = packet.to_jsonld().expect("jsonld");
        let report = validate_semantic_packet_json(&json);
        assert!(report.valid, "{:?}", report.violations);
        assert_eq!(report.validator, VALIDATOR_ID);
    }

    #[test]
    fn validator_rejects_role_drift_and_unknown_fields() {
        let ontology =
            ExchangeOntology::load(&crate::default_root()).expect("load exchange ontology");
        let packet = ontology.semantic_packet(Some(300));
        let mut value: Value = serde_json::to_value(&packet).expect("packet json");
        value["relations"][0]["role"] = json!("definition");
        let report = validate_semantic_packet_value(value);
        assert!(!report.valid);
        assert!(report
            .violations
            .iter()
            .any(|violation| violation.constraint == "sh:hasValue"));

        let mut value: Value = serde_json::to_value(&packet).expect("packet json");
        value["concepts"][0]["unexpected"] = json!(true);
        let report = validate_semantic_packet_value(value);
        assert!(!report.valid);
        assert!(report
            .violations
            .iter()
            .any(|violation| violation.constraint == "sh:closed"));
    }

    #[test]
    fn validator_rejects_non_iri_references_and_context_drift() {
        let ontology =
            ExchangeOntology::load(&crate::default_root()).expect("load exchange ontology");
        let packet = ontology.semantic_packet(Some(300));

        let mut value: Value = serde_json::to_value(&packet).expect("packet json");
        value["relations"][0]["source"] = json!("not a uri with spaces");
        let report = validate_semantic_packet_value(value);
        assert!(!report.valid);
        assert!(report
            .violations
            .iter()
            .any(|violation| violation.constraint == "sh:nodeKind"
                && violation.path == "$.relations[0].source"));

        let mut value: Value = serde_json::to_value(&packet).expect("packet json");
        value["concepts"][0]["parents"] = json!(["concept/bad parent"]);
        let report = validate_semantic_packet_value(value);
        assert!(!report.valid);
        assert!(report
            .violations
            .iter()
            .any(|violation| violation.constraint == "sh:nodeKind"
                && violation.path == "$.concepts[0].parents[0]"));

        let mut value: Value = serde_json::to_value(&packet).expect("packet json");
        value["@context"] = json!([CONTEXT_URL, { "@base": "https://evil.example/" }]);
        let report = validate_semantic_packet_value(value);
        assert!(!report.valid);
        assert!(report.violations.iter().any(
            |violation| violation.constraint == "sh:hasValue" && violation.path == "$.@context"
        ));

        let mut value: Value = serde_json::to_value(&packet).expect("packet json");
        value["baseIri"] = json!("https://evil.example/");
        let report = validate_semantic_packet_value(value);
        assert!(!report.valid);
        assert!(report.violations.iter().any(
            |violation| violation.constraint == "sh:hasValue" && violation.path == "$.baseIri"
        ));
    }

    #[test]
    fn packet_serializes_turtle_and_jsonld_deterministically() {
        let ontology =
            ExchangeOntology::load(&crate::default_root()).expect("load exchange ontology");
        let packet = ontology.semantic_packet(Some(300));
        let jsonld = packet.to_jsonld().expect("jsonld");
        let turtle = packet.to_turtle();
        assert!(jsonld.contains("\"@type\": \"alioth:SemanticPacket\""));
        assert!(jsonld.contains("\"role\": \"structural\""));
        assert!(turtle.contains("a alioth:SemanticPacket"));
        assert!(turtle.contains("alioth:role \"structural\""));
        assert_eq!(jsonld, packet.to_jsonld().expect("jsonld repeat"));
        assert_eq!(turtle, packet.to_turtle());
    }
}
