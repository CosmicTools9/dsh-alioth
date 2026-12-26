mod common;

use common::{bound_package, external_package, producer, snapshot};
use runtime_contract::exchange::{
    BoundPackage, ExternalPackage, ModelSnapshot, Producer, CONTRACT_VERSION,
};

#[test]
fn external_package_round_trip_preserves_independent_versions() {
    let package = external_package();

    package.validate().expect("valid external package");
    let encoded = package.to_deterministic_json().expect("serialize");
    let decoded: ExternalPackage = serde_json::from_str(&encoded).expect("deserialize");

    assert_eq!(decoded.contract_version, CONTRACT_VERSION);
    assert_eq!(decoded.model_version, None);
    assert_eq!(decoded.producer.version, "1.0.0");
    assert_eq!(decoded.to_deterministic_json().expect("serialize"), encoded);
}

#[test]
fn bound_package_round_trip_preserves_independent_versions() {
    let package = bound_package();

    package.validate().expect("valid bound package");
    let encoded = package.to_deterministic_json().expect("serialize");
    let decoded: BoundPackage = serde_json::from_str(&encoded).expect("deserialize");

    assert_eq!(decoded.contract_version, CONTRACT_VERSION);
    assert_eq!(decoded.model_version, "2026.12.1");
    assert_eq!(decoded.producer.version, "1.0.0");
    assert_eq!(decoded.to_deterministic_json().expect("serialize"), encoded);
}

#[test]
fn model_snapshot_round_trip_preserves_versions() {
    let snapshot = snapshot();

    snapshot.validate().expect("valid snapshot");
    let encoded = snapshot.to_deterministic_json().expect("serialize");
    let decoded: ModelSnapshot = serde_json::from_str(&encoded).expect("deserialize");

    assert_eq!(decoded.contract_version, CONTRACT_VERSION);
    assert_eq!(decoded.model_version, "2026.12.1");
    assert_eq!(decoded.producer.version, "1.0.0");
    assert_eq!(decoded.to_deterministic_json().expect("serialize"), encoded);
}

#[test]
fn versions_are_never_inferred_from_each_other() {
    let mut package = bound_package();
    package.model_version = "2027.01.1".to_owned();
    package.producer = Producer {
        name: package.producer.name.clone(),
        version: "9.9.9".to_owned(),
    };

    package.validate().expect("valid bound package");
    let value: serde_json::Value =
        serde_json::from_str(&package.to_deterministic_json().expect("serialize")).expect("decode");

    assert_eq!(value["contract_version"], CONTRACT_VERSION);
    assert_eq!(value["model_version"], "2027.01.1");
    assert_eq!(value["producer"]["version"], "9.9.9");
}

#[test]
fn external_package_rejects_unsupported_contract_version() {
    let mut package = external_package();
    package.contract_version = "2.0.0".to_owned();

    let error = package.validate().expect_err("version must be rejected");
    assert!(error
        .issues
        .iter()
        .any(|issue| issue.field_path.as_deref() == Some("contract_version")));
}

#[test]
fn packages_accept_previous_minor_contract_version() {
    let mut external = external_package();
    external.contract_version = "1.0.0".to_owned();
    external
        .validate()
        .expect("1.0.0 external package stays valid");

    let mut bound = bound_package();
    bound.contract_version = "1.0.0".to_owned();
    bound.validate().expect("1.0.0 bound package stays valid");

    let mut snapshot = snapshot();
    snapshot.contract_version = "1.0.0".to_owned();
    snapshot.validate().expect("1.0.0 snapshot stays valid");
}

#[test]
fn deterministic_encoding_has_no_timestamps_or_whitespace() {
    let encoded = external_package()
        .to_deterministic_json()
        .expect("serialize");

    assert!(!encoded.contains('\n'));
    assert!(!encoded.contains("generated_at"));
    assert!(!encoded.contains("timestamp"));
    assert!(encoded.starts_with('{'));
}

#[test]
fn producer_requires_both_identity_fields() {
    let package = ExternalPackage {
        contract_version: CONTRACT_VERSION.to_owned(),
        model_version: None,
        bound_package_id: None,
        package_id: "external-pkg-1".to_owned(),
        phase: runtime_contract::exchange::ExternalPhase::Observed,
        producer: producer(),
        records: Vec::new(),
    };
    let missing_name = Producer {
        name: String::new(),
        version: package.producer.version.clone(),
    };
    let mut broken = package.clone();
    broken.producer = missing_name;
    let error = broken
        .validate()
        .expect_err("empty producer name must fail");
    assert!(error
        .issues
        .iter()
        .any(|issue| issue.field_path.as_deref() == Some("producer.name")));
}

fn live_source(table: &str, field: Option<&str>) -> runtime_contract::exchange::GraphSourceRef {
    runtime_contract::exchange::GraphSourceRef {
        plane: runtime_contract::exchange::GraphSourcePlane::Live,
        table: Some(table.to_owned()),
        field: field.map(str::to_owned),
        config_path: field.map(|field| format!("isahl_meta.meta_fields:{field}")),
        observed_at: Some("2026-12-10T09:00:00Z".to_owned()),
        model_version: None,
        package_id: None,
    }
}

fn reference_edge(physical_key: &str, target_table: &str) -> runtime_contract::exchange::GraphEdge {
    use runtime_contract::exchange::{
        GraphDerivation, GraphEdge, GraphEdgeKind, GraphReference, GraphStorage,
    };
    let target = format!("collection:isahl.{target_table}");
    GraphEdge {
        presence: None,
        id: format!("reference:isahl.zc_id_agre-pricing.{physical_key}->isahl.{target_table}"),
        kind: GraphEdgeKind::Reference,
        source: "field:isahl.zc_id_agre-pricing:price_stmt".to_owned(),
        target,
        label: None,
        derivation: GraphDerivation::None,
        reference: Some(GraphReference {
            reference_kind: "qk".to_owned(),
            storage: GraphStorage::LocalKey,
            physical_key: physical_key.to_owned(),
            target_table: format!("isahl.{target_table}"),
            inherited_from: None,
        }),
        inherited_from: None,
        sources: vec![live_source("isahl.zc_id_agre-pricing", Some(physical_key))],
    }
}

fn graph_projection() -> runtime_contract::exchange::GraphProjection {
    use runtime_contract::exchange::{
        GraphCollectionNode, GraphFieldNode, GraphFreshness, GraphLens, GraphMode, GraphNode,
        GraphPage, GraphProjection, GraphSourceVersions, CONTRACT_VERSION,
    };
    GraphProjection {
        semantic_bindings: Vec::new(),
        declared_fields: Some(2),
        contract_version: CONTRACT_VERSION.to_owned(),
        lens: GraphLens::Metadata,
        mode: GraphMode::Overview,
        seed: Some("collection:isahl.zc_id_agre-pricing".to_owned()),
        source_versions: GraphSourceVersions {
            live_revision: Some("live-rev-1".to_owned()),
            live_observed_at: Some("2026-12-10T09:00:00Z".to_owned()),
            snapshot_model_version: Some("2026.12.1".to_owned()),
            snapshot_package_id: Some("package-2026.12.1".to_owned()),
            relation_index_version: Some("relation-index-7".to_owned()),
            semantic_index_version: Some("semantic-index-3".to_owned()),
            freshness: GraphFreshness::Fresh,
        },
        nodes: vec![
            GraphNode::Collection(GraphCollectionNode {
                presence: None,
                id: "collection:isahl.zc_id_agre-pricing".to_owned(),
                table: "isahl.zc_id_agre-pricing".to_owned(),
                title: Some("定价协议".to_owned()),
                category: Some("agreement".to_owned()),
                is_leaf: false,
                leaf_count: Some(3),
                sources: vec![live_source("isahl.zc_id_agre-pricing", None)],
            }),
            GraphNode::Field(GraphFieldNode {
                presence: None,
                id: "field:isahl.zc_id_agre-pricing:price_stmt".to_owned(),
                table: "isahl.zc_id_agre-pricing".to_owned(),
                name: "price_stmt".to_owned(),
                data_type: Some("string".to_owned()),
                is_required: false,
                inherited_from: None,
                sources: vec![live_source("isahl.zc_id_agre-pricing", Some("price_stmt"))],
            }),
        ],
        edges: vec![
            reference_edge("price_stmt", "zc_id_scal-common"),
            reference_edge("price_stmt", "zc_id_segm-date"),
        ],
        page: GraphPage {
            total_nodes: Some(2),
            returned_nodes: 2,
            total_edges: Some(2),
            returned_edges: 2,
            truncated: false,
            next_cursor: None,
        },
    }
}

#[test]
fn graph_projection_round_trip_and_string_ids() {
    let projection = graph_projection();
    let encoded = serde_json::to_string(&projection).expect("serialize graph projection");
    let value: serde_json::Value = serde_json::from_str(&encoded).expect("value");
    let decoded: runtime_contract::exchange::GraphProjection =
        serde_json::from_str(&encoded).expect("deserialize graph projection");

    assert_eq!(decoded, projection);

    // IDs are JSON strings on every node, edge and reference payload.
    for node in value["nodes"].as_array().expect("nodes") {
        assert!(node["id"].is_string(), "node id must be a string: {node}");
    }
    for edge in value["edges"].as_array().expect("edges") {
        assert!(edge["id"].is_string(), "edge id must be a string: {edge}");
        assert!(
            edge["source"].is_string(),
            "edge source must be a string: {edge}"
        );
        assert!(
            edge["target"].is_string(),
            "edge target must be a string: {edge}"
        );
    }

    // One qk declaration, two real targets: neither is folded into a family root.
    let edges = value["edges"].as_array().expect("edges");
    assert_eq!(edges.len(), 2);
    let targets: Vec<&str> = edges
        .iter()
        .map(|edge| edge["target"].as_str().expect("target string"))
        .collect();
    assert_eq!(
        targets,
        vec![
            "collection:isahl.zc_id_scal-common",
            "collection:isahl.zc_id_segm-date",
        ]
    );
    for edge in edges {
        assert_eq!(edge["kind"], "reference");
        assert_eq!(edge["reference"]["reference_kind"], "qk");
        assert_eq!(edge["reference"]["storage"], "local_key");
        assert!(edge["reference"]["target_table"].is_string());
    }
    assert_ne!(edges[0]["id"], edges[1]["id"]);
    assert!(edges[0]["id"].is_string() && edges[1]["id"].is_string());

    // contract_version is the DTO shape version, independent of the model version.
    assert_eq!(value["contract_version"], CONTRACT_VERSION);
    assert_eq!(
        value["source_versions"]["snapshot_model_version"],
        "2026.12.1"
    );
    let mut other = graph_projection();
    other.source_versions.snapshot_model_version = Some("2027.01.1".to_owned());
    assert_eq!(other.contract_version, projection.contract_version);

    // Unknown fields and unknown node kinds are rejected.
    let mut unknown_field = value.clone();
    unknown_field["unexpected"] = serde_json::json!(true);
    assert!(
        serde_json::from_value::<runtime_contract::exchange::GraphProjection>(unknown_field)
            .is_err()
    );

    let mut unknown_node_field = value.clone();
    unknown_node_field["nodes"][1]["unexpected"] = serde_json::json!(true);
    assert!(
        serde_json::from_value::<runtime_contract::exchange::GraphProjection>(unknown_node_field)
            .is_err()
    );

    let mut unknown_kind = value.clone();
    unknown_kind["nodes"][0]["kind"] = serde_json::json!("star-cluster");
    assert!(
        serde_json::from_value::<runtime_contract::exchange::GraphProjection>(unknown_kind)
            .is_err()
    );
}

#[test]
fn graph_projection_declared_fields_defaults_to_unknown() {
    use runtime_contract::exchange::GraphProjection;

    let projection = graph_projection();
    let mut value = serde_json::to_value(&projection).expect("serialize");
    assert_eq!(value["declared_fields"], 2);

    // 旧载荷/手搓投影不携带分母时必须反序列化为 None（未知），绝不是 0。
    value
        .as_object_mut()
        .expect("object")
        .remove("declared_fields");
    let decoded: GraphProjection =
        serde_json::from_value(value).expect("decode without declared_fields");
    assert_eq!(decoded.declared_fields, None);
}

#[test]
fn graph_query_defaults_to_metadata_overview() {
    use runtime_contract::exchange::{GraphLens, GraphMode, GraphQuery};

    let query: GraphQuery = serde_json::from_str("{}").expect("empty query");
    assert_eq!(query.lens, GraphLens::Metadata);
    assert_eq!(query.mode, GraphMode::Overview);
    assert_eq!(query.limit, None);
    assert_eq!(query.seed, None);
    assert_eq!(query.hops, None);
    assert_eq!(query.kinds, None);
    assert_eq!(query, GraphQuery::default());

    let value = serde_json::to_value(&query).expect("serialize query");
    assert_eq!(value["lens"], "metadata");
    assert_eq!(value["mode"], "overview");
    assert!(value["limit"].is_null());
}

#[test]
fn relation_node_is_the_sole_carrier_of_relation_metadata() {
    use runtime_contract::exchange::{
        GraphDerivation, GraphEdge, GraphEdgeKind, GraphFreshness, GraphLens, GraphMode, GraphNode,
        GraphPage, GraphProjection, GraphReference, GraphRelationNode, GraphSourceVersions,
        GraphStorage,
    };

    let projection = GraphProjection {
        semantic_bindings: Vec::new(),
        declared_fields: None,
        contract_version: CONTRACT_VERSION.to_owned(),
        lens: GraphLens::Metadata,
        mode: GraphMode::Neighborhood,
        seed: Some("collection:isahl.zc_id_agre-pricing".to_owned()),
        source_versions: GraphSourceVersions {
            live_revision: Some("live-rev-1".to_owned()),
            live_observed_at: None,
            snapshot_model_version: None,
            snapshot_package_id: None,
            relation_index_version: None,
            semantic_index_version: None,
            freshness: GraphFreshness::Unknown,
        },
        nodes: vec![GraphNode::Relation(GraphRelationNode {
            presence: None,
            id: "relation:zc_id_agre-pricing.price_stmt".to_owned(),
            name: "price_stmt".to_owned(),
            mechanism: "qk".to_owned(),
            card: Some("1:N".to_owned()),
            junction_table: Some("isahl.zc_id_agre-pricing-scal".to_owned()),
            left_key: "agre_pricing_id".to_owned(),
            right_key: "scal_statement_id".to_owned(),
            junction_left_key: Some("agre_pricing_ref".to_owned()),
            junction_right_key: Some("scal_statement_ref".to_owned()),
            local_key: Some("agre_price_ref".to_owned()),
            target_key: Some("scal_rev_ref".to_owned()),
            dual_names: vec!["price_stmt_reverse".to_owned()],
            sources: vec![live_source("isahl.zc_id_agre-pricing", Some("price_stmt"))],
        })],
        edges: vec![
            GraphEdge {
                presence: None,
                id: "relation-left:zc_id_agre-pricing.price_stmt".to_owned(),
                kind: GraphEdgeKind::RelationLeft,
                source: "collection:isahl.zc_id_agre-pricing".to_owned(),
                target: "relation:zc_id_agre-pricing.price_stmt".to_owned(),
                label: None,
                derivation: GraphDerivation::None,
                reference: None,
                inherited_from: None,
                sources: vec![live_source("isahl.zc_id_agre-pricing", Some("price_stmt"))],
            },
            GraphEdge {
                presence: None,
                id: "reference:zc_id_agre-pricing.price_stmt->isahl.zc_id_scal-common".to_owned(),
                kind: GraphEdgeKind::Reference,
                source: "relation:zc_id_agre-pricing.price_stmt".to_owned(),
                target: "collection:isahl.zc_id_scal-common".to_owned(),
                label: None,
                derivation: GraphDerivation::None,
                reference: Some(GraphReference {
                    reference_kind: "qk".to_owned(),
                    storage: GraphStorage::Junction,
                    physical_key: "agre_price_ref".to_owned(),
                    target_table: "isahl.zc_id_scal-common".to_owned(),
                    inherited_from: None,
                }),
                inherited_from: None,
                sources: vec![live_source("isahl.zc_id_agre-pricing", Some("price_stmt"))],
            },
        ],
        page: GraphPage {
            total_nodes: None,
            returned_nodes: 1,
            total_edges: None,
            returned_edges: 2,
            truncated: false,
            next_cursor: Some("cursor-1".to_owned()),
        },
    };

    let value = serde_json::to_value(&projection).expect("serialize");
    let node = &value["nodes"][0];

    // The relation node is the authoritative carrier of mechanism, card and every key.
    assert_eq!(node["kind"], "relation");
    assert_eq!(node["mechanism"], "qk");
    assert_eq!(node["card"], "1:N");
    assert_eq!(node["left_key"], "agre_pricing_id");
    assert_eq!(node["right_key"], "scal_statement_id");
    assert_eq!(node["junction_table"], "isahl.zc_id_agre-pricing-scal");
    assert_eq!(node["junction_left_key"], "agre_pricing_ref");
    assert_eq!(node["junction_right_key"], "scal_statement_ref");
    assert_eq!(node["local_key"], "agre_price_ref");
    assert_eq!(node["target_key"], "scal_rev_ref");
    assert_eq!(
        node["dual_names"],
        serde_json::json!(["price_stmt_reverse"])
    );

    // Edge and reference payloads never duplicate relation metadata.
    for edge in value["edges"].as_array().expect("edges") {
        for duplicated in [
            "mechanism",
            "card",
            "left_key",
            "right_key",
            "junction_table",
            "junction_left_key",
            "junction_right_key",
            "local_key",
            "target_key",
            "dual_names",
        ] {
            assert!(
                edge.get(duplicated).is_none(),
                "edge must not duplicate {duplicated}: {edge}"
            );
        }
    }
    let reference = &value["edges"][1]["reference"];
    assert_eq!(reference["storage"], "junction");
    assert!(
        reference.get("card").is_none(),
        "reference must not carry card: {reference}"
    );
    assert!(reference.get("junction_table").is_none());
}

#[test]
fn graph_query_kinds_is_absent_or_comma_separated() {
    use runtime_contract::exchange::GraphQuery;

    let absent: GraphQuery = serde_json::from_str("{}").expect("empty query");
    assert_eq!(absent.kinds, None);

    let filtered: GraphQuery =
        serde_json::from_str(r#"{"kinds":"reference,is-a"}"#).expect("kinds query");
    assert_eq!(filtered.kinds.as_deref(), Some("reference,is-a"));

    let encoded = serde_json::to_value(&filtered).expect("serialize");
    assert_eq!(encoded["kinds"], "reference,is-a");
    let round: GraphQuery = serde_json::from_value(encoded).expect("round trip");
    assert_eq!(round, filtered);
}
