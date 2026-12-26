//! 交换包 / 交换活动的 RDF 面部 — JSON-LD + Turtle，PROV-O 对齐。
//!
//! 图只表达交换承诺与血缘（act / package / record / binding / gap / source / evidence）；
//! 业务 payload 字段仍以 `exchange-contract.schema.json` 为准，不在 RDF 中重复。
//! Turtle 由同一 JSON-LD 图做窄序列化（嵌套节点 / 数组 / `@id` / `@type`），未知键 fail-closed。

use std::collections::BTreeMap;

use runtime_contract::exchange::{
    BindingStatus, BoundPackage, BoundRecord, Coordinates, Evidence, ExchangeAct, ExternalPackage,
    ExternalRecord, MappingGap, ModelRef, Producer, SemanticBinding, SourceRef,
};
use serde_json::{json, Map, Value};

use super::semantic_packet::{iri_segment, literal};

/// JSON-LD 上下文 URL（与 `schema/exchange-package.context.jsonld` 对应）。
pub const EXCHANGE_CONTEXT_URL: &str =
    "https://alioth.isahl.com/ontology/schema/exchange-package.context.jsonld";

/// 交换实例 IRI 基址（JSON-LD `@base`）。
pub const EXCHANGE_INSTANCE_BASE: &str = "https://alioth.isahl.com/ontology/exchange/id/";

/// 交换包 RDF 面的结构版本。
pub const PACKAGE_RDF_VERSION: &str = "1.0.0";

const EXCHANGE_PREFIX: &str = "ex:";
const PROV_PREFIX: &str = "prov:";
const XSD_PREFIX: &str = "xsd:";
const RDFS_PREFIX: &str = "rdfs:";

fn context() -> Value {
    json!([EXCHANGE_CONTEXT_URL, { "@base": EXCHANGE_INSTANCE_BASE }])
}

fn agent(producer: &Producer) -> Value {
    json!({
        "@id": format!(
            "agent/{}/{}",
            iri_segment(&producer.name),
            iri_segment(&producer.version)
        ),
        "@type": "prov:SoftwareAgent",
        "ex:name": producer.name.as_str(),
        "ex:version": producer.version.as_str(),
    })
}

fn source_ref_node(source: &SourceRef) -> Value {
    let mut map = Map::new();
    map.insert(
        "@id".to_string(),
        json!(format!(
            "source/{}/{}/{}",
            iri_segment(&source.system),
            iri_segment(&source.object_type),
            iri_segment(&source.external_id)
        )),
    );
    map.insert("@type".to_string(), json!("ex:SourceRef"));
    map.insert("ex:system".to_string(), json!(source.system.as_str()));
    map.insert(
        "ex:objectType".to_string(),
        json!(source.object_type.as_str()),
    );
    map.insert(
        "ex:externalId".to_string(),
        json!(source.external_id.as_str()),
    );
    insert_optional_string(&mut map, "ex:uri", source.uri.as_deref());
    Value::Object(map)
}

fn evidence_node(evidence: &Evidence, index: usize) -> Value {
    let id = match evidence.content_hash.as_deref() {
        Some(hash) if !hash.is_empty() => format!("evidence/{}", iri_segment(hash)),
        _ => format!(
            "evidence/{}/{}/{}",
            iri_segment(&evidence.source.system),
            iri_segment(&evidence.source.external_id),
            index
        ),
    };
    let mut map = Map::new();
    map.insert("@id".to_string(), json!(id));
    map.insert("@type".to_string(), json!("ex:Evidence"));
    map.insert(
        "prov:wasDerivedFrom".to_string(),
        source_ref_node(&evidence.source),
    );
    map.insert(
        "ex:sourceGrade".to_string(),
        json!({"@id": format!("ex:grade-{}", kebab(&format!("{:?}", evidence.source_grade)))}),
    );
    if let Some(confidence) = evidence.confidence {
        map.insert("ex:confidence".to_string(), json!(confidence));
    }
    insert_optional_string(&mut map, "ex:contentHash", evidence.content_hash.as_deref());
    if let Some(extractor) = &evidence.extractor {
        map.insert("prov:wasAttributedTo".to_string(), agent(extractor));
    }
    Value::Object(map)
}

fn gap_node(gap: &MappingGap) -> Value {
    json!({
        "@type": "ex:MappingGap",
        "ex:recordKey": gap.record_key.as_str(),
        "ex:fieldPath": gap.field_path.as_str(),
        "ex:reason": {"@id": format!("ex:reason-{}", kebab(&format!("{:?}", gap.reason)))},
        "ex:candidate": string_array(&gap.candidates),
    })
}

fn target_node(target: &ModelRef) -> Value {
    let mut map = Map::new();
    map.insert("@type".to_string(), json!("ex:ModelTarget"));
    map.insert(
        "ex:collection".to_string(),
        json!(target.collection.as_str()),
    );
    insert_optional_string(&mut map, "ex:field", target.field.as_deref());
    Value::Object(map)
}

fn coordinates_node(coordinates: &Coordinates) -> Value {
    let mut map = Map::new();
    map.insert("@type".to_string(), json!("ex:Coordinates"));
    insert_optional_string(&mut map, "ex:scene", coordinates.scene.as_deref());
    insert_optional_string(&mut map, "ex:factor", coordinates.factor.as_deref());
    insert_optional_string(&mut map, "ex:function", coordinates.function.as_deref());
    Value::Object(map)
}

fn binding_node(binding: &SemanticBinding) -> Value {
    let mut map = Map::new();
    map.insert("@type".to_string(), json!("ex:SemanticBinding"));
    map.insert(
        "ex:status".to_string(),
        json!({"@id": binding_status_iri(binding.status)}),
    );
    if !binding.targets.is_empty() {
        map.insert(
            "ex:target".to_string(),
            Value::Array(binding.targets.iter().map(target_node).collect()),
        );
    }
    map.insert(
        "ex:coordinates".to_string(),
        coordinates_node(&binding.coordinates),
    );
    if !binding.evidence.is_empty() {
        map.insert(
            "ex:evidence".to_string(),
            Value::Array(
                binding
                    .evidence
                    .iter()
                    .enumerate()
                    .map(|(index, evidence)| evidence_node(evidence, index))
                    .collect(),
            ),
        );
    }
    if !binding.gaps.is_empty() {
        map.insert(
            "ex:gap".to_string(),
            Value::Array(binding.gaps.iter().map(gap_node).collect()),
        );
    }
    Value::Object(map)
}

fn external_record_base(
    package_id: &str,
    profile: &str,
    kind: &str,
    record_key: &str,
    idempotency_key: &str,
    source: &SourceRef,
) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(
        "@id".to_string(),
        json!(format!(
            "record/{}/{}",
            iri_segment(package_id),
            iri_segment(record_key)
        )),
    );
    map.insert("@type".to_string(), json!(kind));
    map.insert("ex:profile".to_string(), json!(profile));
    map.insert("ex:recordKey".to_string(), json!(record_key));
    map.insert("ex:idempotencyKey".to_string(), json!(idempotency_key));
    map.insert("prov:wasDerivedFrom".to_string(), source_ref_node(source));
    map
}

fn external_record_node(package_id: &str, record: &ExternalRecord) -> Value {
    match record {
        ExternalRecord::ProviderRecord(record) => {
            let mut map = external_record_base(
                package_id,
                "provider_record",
                "ex:ProviderRecord",
                &record.record_key,
                &record.idempotency_key,
                &record.source,
            );
            insert_optional_string(&mut map, "ex:contentHash", record.content_hash.as_deref());
            insert_optional_string(&mut map, "ex:observedAt", record.observed_at.as_deref());
            Value::Object(map)
        }
        ExternalRecord::Document(record) => {
            let mut map = external_record_base(
                package_id,
                "document",
                "ex:Document",
                &record.record_key,
                &record.idempotency_key,
                &record.source,
            );
            map.insert(
                "ex:contentHash".to_string(),
                json!(record.content_hash.as_str()),
            );
            insert_optional_string(&mut map, "ex:title", record.title.as_deref());
            map.insert("prov:wasAttributedTo".to_string(), agent(&record.extractor));
            Value::Object(map)
        }
        ExternalRecord::KnowledgeCandidate(record) => {
            let mut map = external_record_base(
                package_id,
                "knowledge_candidate",
                "ex:KnowledgeCandidate",
                &record.record_key,
                &record.idempotency_key,
                &record.source,
            );
            map.insert("ex:code".to_string(), json!(record.code.as_str()));
            map.insert("ex:title".to_string(), json!(record.title.as_str()));
            map.insert(
                "ex:contentHash".to_string(),
                json!(record.content_hash.as_str()),
            );
            insert_optional_string(&mut map, "ex:parentCode", record.parent_code.as_deref());
            insert_optional_string(&mut map, "ex:level", record.level.as_deref());
            insert_optional_string(&mut map, "ex:jurisdiction", record.jurisdiction.as_deref());
            if !record.evidence.is_empty() {
                map.insert(
                    "ex:evidence".to_string(),
                    Value::Array(
                        record
                            .evidence
                            .iter()
                            .enumerate()
                            .map(|(index, evidence)| evidence_node(evidence, index))
                            .collect(),
                    ),
                );
            }
            Value::Object(map)
        }
    }
}

fn bound_record_base(
    package_id: &str,
    profile: &str,
    kind: &str,
    record_key: &str,
    observed_package_id: &str,
    external_record_key: &str,
) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(
        "@id".to_string(),
        json!(format!(
            "record/{}/{}",
            iri_segment(package_id),
            iri_segment(record_key)
        )),
    );
    map.insert("@type".to_string(), json!(kind));
    map.insert("ex:profile".to_string(), json!(profile));
    map.insert("ex:recordKey".to_string(), json!(record_key));
    map.insert(
        "ex:externalRecordKey".to_string(),
        json!(external_record_key),
    );
    map.insert(
        "prov:wasDerivedFrom".to_string(),
        json!({"@id": format!("package/{}", iri_segment(observed_package_id))}),
    );
    map
}

fn bound_record_node(package_id: &str, record: &BoundRecord) -> Value {
    match record {
        BoundRecord::BusinessRecord(record) => {
            let mut map = bound_record_base(
                package_id,
                "business_record",
                "ex:BusinessRecord",
                &record.record_key,
                &record.observed_package_id,
                &record.external_record_key,
            );
            map.insert("ex:binding".to_string(), binding_node(&record.binding));
            map.insert(
                "ex:fieldBindingCount".to_string(),
                json!(record.fields.len()),
            );
            map.insert(
                "ex:relationBindingCount".to_string(),
                json!(record.relations.len()),
            );
            Value::Object(map)
        }
        BoundRecord::KnowledgeUnit(record) => {
            let mut map = bound_record_base(
                package_id,
                "knowledge_unit",
                "ex:KnowledgeUnit",
                &record.record_key,
                &record.observed_package_id,
                &record.external_record_key,
            );
            map.insert("ex:binding".to_string(), binding_node(&record.binding));
            map.insert("ex:code".to_string(), json!(record.code.as_str()));
            map.insert("ex:title".to_string(), json!(record.title.as_str()));
            map.insert(
                "ex:contentHash".to_string(),
                json!(record.content_hash.as_str()),
            );
            insert_optional_string(&mut map, "ex:parentCode", record.parent_code.as_deref());
            map.insert(
                "ex:fieldBindingCount".to_string(),
                json!(record.fields.len()),
            );
            Value::Object(map)
        }
    }
}

/// `ExternalPackage` 的 JSON-LD 图。
pub fn external_package_graph(package: &ExternalPackage) -> Value {
    let mut map = Map::new();
    map.insert("@context".to_string(), context());
    map.insert(
        "@id".to_string(),
        json!(format!("package/{}", iri_segment(&package.package_id))),
    );
    map.insert("@type".to_string(), json!("ex:ExternalPackage"));
    map.insert(
        "ex:packageId".to_string(),
        json!(package.package_id.as_str()),
    );
    map.insert(
        "ex:contractVersion".to_string(),
        json!(package.contract_version.as_str()),
    );
    map.insert(
        "ex:phase".to_string(),
        json!({"@id": format!("ex:phase-{}", kebab(&format!("{:?}", package.phase)))}),
    );
    insert_optional_string(
        &mut map,
        "ex:modelVersion",
        package.model_version.as_deref(),
    );
    map.insert("prov:wasAttributedTo".to_string(), agent(&package.producer));
    if let Some(bound_package_id) = &package.bound_package_id {
        map.insert(
            "prov:wasDerivedFrom".to_string(),
            json!({"@id": format!("package/{}", iri_segment(bound_package_id))}),
        );
    }
    if !package.records.is_empty() {
        map.insert(
            "ex:record".to_string(),
            Value::Array(
                package
                    .records
                    .iter()
                    .map(|record| external_record_node(&package.package_id, record))
                    .collect(),
            ),
        );
    }
    Value::Object(map)
}

/// `BoundPackage` 的 JSON-LD 图。
pub fn bound_package_graph(package: &BoundPackage) -> Value {
    let mut map = Map::new();
    map.insert("@context".to_string(), context());
    map.insert(
        "@id".to_string(),
        json!(format!("package/{}", iri_segment(&package.package_id))),
    );
    map.insert("@type".to_string(), json!("ex:BoundPackage"));
    map.insert(
        "ex:packageId".to_string(),
        json!(package.package_id.as_str()),
    );
    map.insert(
        "ex:contractVersion".to_string(),
        json!(package.contract_version.as_str()),
    );
    map.insert(
        "ex:modelVersion".to_string(),
        json!(package.model_version.as_str()),
    );
    map.insert("prov:wasAttributedTo".to_string(), agent(&package.producer));
    map.insert(
        "prov:wasDerivedFrom".to_string(),
        json!({"@id": format!("package/{}", iri_segment(&package.observed_package_id))}),
    );
    if !package.records.is_empty() {
        map.insert(
            "ex:record".to_string(),
            Value::Array(
                package
                    .records
                    .iter()
                    .map(|record| bound_record_node(&package.package_id, record))
                    .collect(),
            ),
        );
    }
    Value::Object(map)
}

/// `ExchangeAct` 的 JSON-LD 图。
pub fn exchange_act_graph(act: &ExchangeAct) -> Value {
    let mut map = Map::new();
    map.insert("@context".to_string(), context());
    map.insert(
        "@id".to_string(),
        json!(format!("act/{}", iri_segment(&act.exchange_id))),
    );
    map.insert("@type".to_string(), json!("ex:ExchangeAct"));
    map.insert("ex:exchangeId".to_string(), json!(act.exchange_id.as_str()));
    map.insert(
        "ex:idempotencyKey".to_string(),
        json!(act.idempotency_key.as_str()),
    );
    map.insert(
        "ex:contentHash".to_string(),
        json!(act.content_hash.as_str()),
    );
    map.insert("ex:namespace".to_string(), json!(act.namespace.as_str()));
    map.insert(
        "ex:contractVersion".to_string(),
        json!(act.contract_version.as_str()),
    );
    insert_optional_string(&mut map, "ex:modelVersion", act.model_version.as_deref());
    map.insert(
        "ex:direction".to_string(),
        json!({"@id": format!("ex:direction-{}", kebab(&format!("{:?}", act.direction)))}),
    );
    map.insert(
        "ex:state".to_string(),
        json!({"@id": format!("ex:state-{}", kebab(&format!("{:?}", act.state)))}),
    );
    map.insert("ex:producer".to_string(), agent(&act.producer));
    if let Some(consumer) = &act.consumer {
        map.insert("ex:consumer".to_string(), agent(consumer));
    }
    if let Some(observed_package_id) = &act.observed_package_id {
        map.insert(
            "ex:observedPackage".to_string(),
            json!({"@id": format!("package/{}", iri_segment(observed_package_id))}),
        );
    }
    if let Some(bound_package_id) = &act.bound_package_id {
        map.insert(
            "ex:boundPackage".to_string(),
            json!({"@id": format!("package/{}", iri_segment(bound_package_id))}),
        );
    }
    if let Some(projected_package_id) = &act.projected_package_id {
        map.insert(
            "ex:projectedPackage".to_string(),
            json!({"@id": format!("package/{}", iri_segment(projected_package_id))}),
        );
    }
    if let Some(binding_status) = act.binding_status {
        map.insert(
            "ex:bindingStatus".to_string(),
            json!({"@id": binding_status_iri(binding_status)}),
        );
    }
    if !act.gaps.is_empty() {
        map.insert(
            "ex:gap".to_string(),
            Value::Array(act.gaps.iter().map(gap_node).collect()),
        );
    }
    if !act.provenance.source_refs.is_empty() {
        map.insert(
            "ex:sourceRef".to_string(),
            Value::Array(
                act.provenance
                    .source_refs
                    .iter()
                    .map(source_ref_node)
                    .collect(),
            ),
        );
    }
    if !act.provenance.evidence.is_empty() {
        map.insert(
            "prov:used".to_string(),
            Value::Array(
                act.provenance
                    .evidence
                    .iter()
                    .enumerate()
                    .map(|(index, evidence)| evidence_node(evidence, index))
                    .collect(),
            ),
        );
    }
    Value::Object(map)
}

/// JSON-LD 序列化（确定性 pretty JSON）。
pub fn to_jsonld(graph: &Value) -> Result<String, String> {
    serde_json::to_string_pretty(graph).map_err(|error| format!("JSON-LD 序列化失败: {error}"))
}

/// Turtle 序列化（同一 JSON-LD 图的窄序列化；未知键/空数组 fail-closed）。
pub fn to_turtle(graph: &Value) -> Result<String, String> {
    let mut nodes: BTreeMap<String, &Value> = BTreeMap::new();
    collect_nodes(graph, &mut nodes);
    let mut out = String::new();
    out.push_str("@prefix ex: <https://alioth.isahl.com/ontology/exchange#> .\n");
    out.push_str("@prefix prov: <http://www.w3.org/ns/prov#> .\n");
    out.push_str("@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n");
    out.push_str("@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\n");
    for (id, node) in nodes {
        let Value::Object(map) = node else {
            return Err(format!("Turtle: node {id} 不是对象"));
        };
        let props = render_props(map)?;
        out.push_str(&format!("{} {} .\n\n", resolve_iri(&id), props));
    }
    Ok(out)
}

pub fn exchange_act_jsonld(act: &ExchangeAct) -> Result<String, String> {
    to_jsonld(&exchange_act_graph(act))
}

pub fn exchange_act_turtle(act: &ExchangeAct) -> Result<String, String> {
    to_turtle(&exchange_act_graph(act))
}

pub fn external_package_jsonld(package: &ExternalPackage) -> Result<String, String> {
    to_jsonld(&external_package_graph(package))
}

pub fn external_package_turtle(package: &ExternalPackage) -> Result<String, String> {
    to_turtle(&external_package_graph(package))
}

pub fn bound_package_jsonld(package: &BoundPackage) -> Result<String, String> {
    to_jsonld(&bound_package_graph(package))
}

pub fn bound_package_turtle(package: &BoundPackage) -> Result<String, String> {
    to_turtle(&bound_package_graph(package))
}

fn collect_nodes<'a>(value: &'a Value, nodes: &mut BTreeMap<String, &'a Value>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(id)) = map.get("@id") {
                if map.keys().any(|key| key != "@id" && key != "@context") {
                    nodes.entry(id.clone()).or_insert(value);
                }
            }
            for (key, child) in map {
                if key == "@id" || key == "@context" {
                    continue;
                }
                collect_nodes(child, nodes);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_nodes(item, nodes);
            }
        }
        _ => {}
    }
}

fn render_props(map: &Map<String, Value>) -> Result<String, String> {
    let mut parts = Vec::new();
    if let Some(kind) = map.get("@type") {
        parts.push(format!("a {}", render_type(kind)?));
    }
    for (key, value) in map {
        if key == "@id" || key == "@context" || key == "@type" {
            continue;
        }
        let predicate = expand_key(key)?;
        let rendered = render_value(value)?;
        parts.push(format!("{predicate} {rendered}"));
    }
    if parts.is_empty() {
        return Err("Turtle: node 无属性".to_string());
    }
    Ok(parts.join(" ;\n    "))
}

fn render_type(value: &Value) -> Result<String, String> {
    match value {
        Value::String(kind) => Ok(resolve_iri(kind)),
        Value::Array(types) => {
            let rendered = types
                .iter()
                .map(render_type)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rendered.join(", "))
        }
        _ => Err("Turtle: @type 必须为字符串或数组".to_string()),
    }
}

fn render_value(value: &Value) -> Result<String, String> {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(id)) = map.get("@id") {
                return Ok(resolve_iri(id));
            }
            let props = render_props(map)?;
            Ok(format!("[\n        {props} \n    ]"))
        }
        Value::Array(items) => {
            if items.is_empty() {
                return Err("Turtle: 空数组不可序列化".to_string());
            }
            let rendered = items
                .iter()
                .map(render_value)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rendered.join(", "))
        }
        Value::String(value) => Ok(literal(value)),
        Value::Number(value) => Ok(value.to_string()),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Null => Err("Turtle: null 不可序列化".to_string()),
    }
}

fn expand_key(key: &str) -> Result<String, String> {
    if [EXCHANGE_PREFIX, PROV_PREFIX, XSD_PREFIX, RDFS_PREFIX]
        .iter()
        .any(|prefix| key.starts_with(prefix))
    {
        Ok(key.to_string())
    } else {
        Err(format!("Turtle: 未知谓词 {key}"))
    }
}

fn resolve_iri(value: &str) -> String {
    if value.starts_with("http://") || value.starts_with("https://") || value.starts_with("urn:") {
        format!("<{value}>")
    } else if [EXCHANGE_PREFIX, PROV_PREFIX, XSD_PREFIX, RDFS_PREFIX]
        .iter()
        .any(|prefix| value.starts_with(prefix))
    {
        value.to_string()
    } else {
        format!("<{EXCHANGE_INSTANCE_BASE}{value}>")
    }
}

fn binding_status_iri(status: BindingStatus) -> String {
    format!("ex:status-{}", kebab(&format!("{status:?}")))
}

fn insert_optional_string(map: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        map.insert(key.to_string(), json!(value));
    }
}

fn string_array(values: &[String]) -> Value {
    Value::Array(values.iter().cloned().map(Value::String).collect())
}

fn kebab(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for (index, ch) in name.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if index > 0 {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use runtime_contract::exchange::{
        sha256_hex, BoundPackage, BoundRecord, BusinessRecord, BusinessRecordProfile, Coordinates,
        Evidence, ExchangeAct, ExchangeActState, ExchangeDirection, ExternalPackage, ExternalPhase,
        ExternalRecord, MappingGap, MappingGapReason, ModelRef, Producer, ProviderRecord,
        ProviderRecordProfile, SemanticBinding, SourceGrade, SourceRef,
    };
    use serde_json::json;

    fn producer() -> Producer {
        Producer {
            name: "fixture-mapper".to_string(),
            version: "1.0.0".to_string(),
        }
    }

    fn source() -> SourceRef {
        SourceRef {
            system: "fixture-erp".to_string(),
            object_type: "customer".to_string(),
            external_id: "c-1".to_string(),
            uri: Some("https://fixture.test/customers/c-1".to_string()),
        }
    }

    fn evidence() -> Evidence {
        Evidence {
            source: source(),
            raw_ref: None,
            extractor: Some(producer()),
            content_hash: Some(sha256_hex(b"hello")),
            source_grade: SourceGrade::External,
            confidence: Some(0.9),
        }
    }

    fn observed_act() -> ExchangeAct {
        ExchangeAct {
            contract_version: runtime_contract::exchange::CONTRACT_VERSION.to_string(),
            exchange_id: "exchange-1".to_string(),
            idempotency_key: "idem-exchange-1".to_string(),
            content_hash: sha256_hex(b"exchange"),
            namespace: "fixture-ns".to_string(),
            direction: ExchangeDirection::Inbound,
            state: ExchangeActState::Observed,
            model_version: None,
            producer: producer(),
            consumer: None,
            observed_package_id: Some("external-pkg-1".to_string()),
            bound_package_id: None,
            projected_package_id: None,
            binding_status: None,
            gaps: Vec::new(),
            provenance: runtime_contract::exchange::ExchangeProvenance {
                source_refs: vec![source()],
                evidence: vec![evidence()],
            },
        }
    }

    fn external_package() -> ExternalPackage {
        ExternalPackage {
            contract_version: runtime_contract::exchange::CONTRACT_VERSION.to_string(),
            model_version: None,
            bound_package_id: None,
            package_id: "external-pkg-1".to_string(),
            phase: ExternalPhase::Observed,
            producer: producer(),
            records: vec![ExternalRecord::ProviderRecord(ProviderRecord {
                profile: ProviderRecordProfile::ProviderRecord,
                record_key: "r-1".to_string(),
                idempotency_key: "idem-r-1".to_string(),
                source: source(),
                fields: BTreeMap::new(),
                revision: None,
                raw_ref: None,
                content_hash: Some(sha256_hex(b"payload")),
                observed_at: None,
            })],
        }
    }

    fn bound_package() -> BoundPackage {
        let binding = SemanticBinding {
            status: BindingStatus::Partial,
            targets: vec![ModelRef {
                collection: "customer".to_string(),
                field: None,
            }],
            coordinates: Coordinates {
                scene: Some("sales".to_string()),
                factor: None,
                function: None,
            },
            evidence: vec![evidence()],
            gaps: vec![MappingGap {
                record_key: "r-1".to_string(),
                field_path: "fields.scene".to_string(),
                reason: MappingGapReason::AmbiguousCandidate,
                candidates: vec!["sales".to_string(), "trade".to_string()],
            }],
        };
        BoundPackage {
            contract_version: runtime_contract::exchange::CONTRACT_VERSION.to_string(),
            model_version: "v10.1.21".to_string(),
            package_id: "bound-pkg-1".to_string(),
            producer: producer(),
            observed_package_id: "external-pkg-1".to_string(),
            records: vec![BoundRecord::BusinessRecord(BusinessRecord {
                profile: BusinessRecordProfile::BusinessRecord,
                record_key: "r-1".to_string(),
                observed_package_id: "external-pkg-1".to_string(),
                external_record_key: "r-1".to_string(),
                binding,
                fields: Vec::new(),
                relations: Vec::new(),
            })],
        }
    }

    #[test]
    fn act_graph_uses_exchange_and_prov_terms() {
        let json = exchange_act_jsonld(&observed_act()).expect("jsonld");
        assert!(json.contains("\"@type\": \"ex:ExchangeAct\""));
        assert!(json.contains("\"ex:producer\""));
        assert!(json.contains("\"@type\": \"prov:SoftwareAgent\""));
        assert!(json.contains("\"ex:sourceRef\""));
        assert!(json.contains("\"prov:used\""));
        assert!(json.contains("\"ex:state-observed\""));
    }

    #[test]
    fn external_package_graph_covers_records_and_sources() {
        let json = external_package_jsonld(&external_package()).expect("jsonld");
        assert!(json.contains("\"@type\": \"ex:ExternalPackage\""));
        assert!(json.contains("\"ex:record\""));
        assert!(json.contains("\"@type\": \"ex:ProviderRecord\""));
        assert!(json.contains("\"prov:wasDerivedFrom\""));
        assert!(json.contains("\"@type\": \"ex:SourceRef\""));
    }

    #[test]
    fn bound_package_graph_covers_binding_and_gaps() {
        let json = bound_package_jsonld(&bound_package()).expect("jsonld");
        assert!(json.contains("\"@type\": \"ex:BoundPackage\""));
        assert!(json.contains("\"ex:binding\""));
        assert!(json.contains("\"ex:status-partial\""));
        assert!(json.contains("\"ex:gap\""));
        assert!(json.contains("\"ex:reason-ambiguous-candidate\""));
        assert!(json.contains("\"ex:fieldBindingCount\""));
    }

    #[test]
    fn turtle_contains_expected_triples_and_is_deterministic() {
        let graph = exchange_act_graph(&observed_act());
        let turtle = to_turtle(&graph).expect("turtle");
        assert!(turtle.contains("a ex:ExchangeAct"));
        assert!(turtle.contains("ex:producer"));
        assert!(turtle.contains("prov:SoftwareAgent"));
        assert!(turtle.contains("<https://alioth.isahl.com/ontology/exchange/id/act/exchange-1>"));
        assert_eq!(turtle, to_turtle(&graph).expect("turtle repeat"));
        assert_eq!(
            to_jsonld(&graph).expect("jsonld"),
            to_jsonld(&graph).expect("jsonld repeat")
        );
    }

    #[test]
    fn turtle_serializes_external_record_nodes() {
        let turtle = to_turtle(&external_package_graph(&external_package())).expect("turtle");
        assert!(turtle.contains("a ex:ProviderRecord"));
        assert!(turtle.contains("prov:wasDerivedFrom"));
        assert!(turtle.contains("a ex:SourceRef"));
    }

    #[test]
    fn turtle_serializes_binding_and_gap_nodes() {
        let turtle = to_turtle(&bound_package_graph(&bound_package())).expect("turtle");
        assert!(turtle.contains("a ex:SemanticBinding"));
        assert!(turtle.contains("ex:status-partial"));
        assert!(turtle.contains("a ex:MappingGap"));
        assert!(turtle.contains("ex:reason-ambiguous-candidate"));
        assert!(turtle.contains("ex:candidate"));
    }

    #[test]
    fn schema_artifacts_cover_exchange_and_prov_terms() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let context = std::fs::read_to_string(root.join("schema/exchange-package.context.jsonld"))
            .expect("context");
        assert!(context.contains("https://alioth.isahl.com/ontology/exchange#"));
        assert!(context.contains("http://www.w3.org/ns/prov#"));

        let tbox = std::fs::read_to_string(root.join("schema/exchange-package.ttl")).expect("tbox");
        assert!(tbox.contains("ex:ExchangeAct"));
        assert!(tbox.contains("prov:wasAssociatedWith"));
        assert!(tbox.contains("prov:wasDerivedFrom"));

        let shacl =
            std::fs::read_to_string(root.join("schema/exchange-package.shacl.ttl")).expect("shacl");
        assert!(shacl.contains("ex:ExchangeActShape"));
        assert!(shacl.contains("sh:closed true"));
        assert!(shacl.contains("ex:ProviderRecordShape"));
    }

    #[test]
    fn turtle_rejects_unknown_predicates_and_empty_arrays() {
        let unknown = json!({
            "@context": [],
            "@id": "act/x",
            "@type": "ex:ExchangeAct",
            "unknown": "value",
        });
        assert!(to_turtle(&unknown).is_err());

        let empty = json!({
            "@context": [],
            "@id": "act/x",
            "@type": "ex:ExchangeAct",
            "ex:gap": [],
        });
        assert!(to_turtle(&empty).is_err());
    }
}
