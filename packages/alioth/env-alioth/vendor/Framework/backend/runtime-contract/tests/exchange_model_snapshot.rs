mod common;

use common::snapshot;
use runtime_contract::exchange::{CoordinateAxis, ModelSnapshot, ValidationCode};

fn codes(snapshot: &ModelSnapshot) -> Vec<ValidationCode> {
    snapshot
        .validate()
        .expect_err("snapshot must be rejected")
        .issues
        .into_iter()
        .map(|issue| issue.code)
        .collect()
}

#[test]
fn valid_snapshot_passes_and_is_deterministic() {
    let snapshot = snapshot();
    snapshot.validate().expect("valid snapshot");
    let encoded = snapshot.to_deterministic_json().expect("serialize");
    assert_eq!(
        encoded,
        snapshot.to_deterministic_json().expect("serialize again")
    );
}

#[test]
fn snapshot_has_no_namespace_scope() {
    let value = serde_json::to_value(snapshot()).expect("serialize");
    assert!(value.get("namespace").is_none());
    assert!(!value.to_string().contains("namespace"));

    let mut with_namespace = value;
    with_namespace["namespace"] = serde_json::json!("WZ");
    serde_json::from_value::<ModelSnapshot>(with_namespace)
        .expect_err("namespace must not be representable on a snapshot");
}

#[test]
fn snapshot_requires_model_version() {
    let mut snapshot = snapshot();
    snapshot.model_version = String::new();

    assert!(codes(&snapshot).contains(&ValidationCode::InvalidVersion));
}

#[test]
fn duplicate_concepts_are_rejected() {
    let mut snapshot = snapshot();
    let original = snapshot.concepts[0].clone();
    snapshot.concepts.push(original);

    assert!(codes(&snapshot).contains(&ValidationCode::DuplicateDefinition));
}

#[test]
fn unknown_inheritance_parents_are_rejected() {
    let mut snapshot = snapshot();
    snapshot.concepts[1].parents = vec!["missing_parent".to_owned()];

    let report = snapshot.validate().expect_err("unknown parent must fail");
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.code == ValidationCode::UnknownParent));
}

#[test]
fn cyclic_inheritance_is_rejected() {
    let mut snapshot = snapshot();
    snapshot.concepts[0].parents = vec!["vip_customer".to_owned()];

    assert!(codes(&snapshot).contains(&ValidationCode::CyclicInheritance));
}

#[test]
fn self_inheritance_is_rejected() {
    let mut snapshot = snapshot();
    snapshot.concepts[0].parents = vec!["customer".to_owned()];

    assert!(codes(&snapshot).contains(&ValidationCode::CyclicInheritance));
}

#[test]
fn duplicate_relation_names_are_rejected() {
    let mut snapshot = snapshot();
    let duplicate = snapshot.relations[0].clone();
    snapshot.relations.push(duplicate);

    assert!(codes(&snapshot).contains(&ValidationCode::DuplicateDefinition));
}

#[test]
fn semantics_must_target_a_model_field() {
    let mut snapshot = snapshot();
    snapshot.semantics[0].target.field = None;

    let report = snapshot
        .validate()
        .expect_err("semantic target must be a field");
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.field_path.as_deref() == Some("semantics[0].target.field")));
}

#[test]
fn duplicate_coordinate_axes_are_rejected() {
    let mut snapshot = snapshot();
    snapshot.dimensions.push(CoordinateAxis::Scene);

    assert!(codes(&snapshot).contains(&ValidationCode::DuplicateDefinition));
}

#[test]
fn snapshot_carries_axis_definitions_not_concrete_codes() {
    let value = serde_json::to_value(snapshot()).expect("serialize");
    assert_eq!(
        value["dimensions"],
        serde_json::json!(["scene", "factor", "function"])
    );
}

#[test]
fn committed_artifact_matches_rust_contract() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/exchange-model-snapshot.json");
    let text = std::fs::read_to_string(path).expect("committed snapshot artifact must exist");
    let snapshot: ModelSnapshot =
        serde_json::from_str(&text).expect("committed artifact must deserialize as ModelSnapshot");
    snapshot
        .validate()
        .expect("committed snapshot must validate");
    assert_eq!(
        text,
        format!(
            "{}\n",
            snapshot
                .to_deterministic_json()
                .expect("committed snapshot must serialize")
        ),
        "committed artifact MUST equal the contract's deterministic serialization (zero hand-copy)"
    );
}
