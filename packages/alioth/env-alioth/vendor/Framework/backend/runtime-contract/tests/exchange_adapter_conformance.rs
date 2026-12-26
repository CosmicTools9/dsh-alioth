mod common;

use common::external_package;
use runtime_contract::exchange::{
    BoundPackage, ExternalPackage, ExternalPhase, ValidationCode, CONTRACT_VERSION,
};
use serde_json::{json, Value};

fn serialized() -> Value {
    serde_json::to_value(external_package()).expect("serialize fixture")
}

fn errors(package: &ExternalPackage) -> Vec<ValidationCode> {
    package
        .validate()
        .expect_err("package must be rejected")
        .issues
        .into_iter()
        .map(|issue| issue.code)
        .collect()
}

#[test]
fn observed_package_must_not_carry_model_semantics() {
    let mut package = external_package();
    package.model_version = Some("2026.12.1".to_owned());
    assert!(errors(&package).contains(&ValidationCode::InvalidPhase));

    let mut with_lineage = external_package();
    with_lineage.bound_package_id = Some("bound-pkg-1".to_owned());
    assert!(errors(&with_lineage).contains(&ValidationCode::InvalidPhase));
}

#[test]
fn projected_package_requires_versions_and_only_provider_records() {
    let mut package = external_package();
    package.phase = ExternalPhase::Projected;
    package.model_version = Some("2026.12.1".to_owned());
    package.bound_package_id = Some("bound-pkg-1".to_owned());
    package.records.truncate(1);
    package
        .validate()
        .expect("provider-only projection is valid");

    let mut with_document = external_package();
    with_document.phase = ExternalPhase::Projected;
    with_document.model_version = Some("2026.12.1".to_owned());
    with_document.bound_package_id = Some("bound-pkg-1".to_owned());
    let codes = errors(&with_document);
    assert!(codes.contains(&ValidationCode::InvalidPhase));
}

#[test]
fn projected_package_requires_non_empty_model_version_and_lineage() {
    let mut missing = external_package();
    missing.phase = ExternalPhase::Projected;
    missing.records.truncate(1);
    let report = missing
        .validate()
        .expect_err("projected package without versions must fail");
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.field_path.as_deref() == Some("model_version")));
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.field_path.as_deref() == Some("bound_package_id")));

    let mut empty = external_package();
    empty.phase = ExternalPhase::Projected;
    empty.model_version = Some(String::new());
    empty.bound_package_id = Some(String::new());
    empty.records.truncate(1);
    let report = empty
        .validate()
        .expect_err("empty projected versions must fail");
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.code == ValidationCode::InvalidVersion));
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.code == ValidationCode::MissingField));
}

#[test]
fn external_package_rejects_model_semantics_fields() {
    for field in ["coordinates", "model_ref", "write", "sql"] {
        let mut value = serialized();
        value[field] = json!({"scene": "sales"});
        let error = serde_json::from_value::<ExternalPackage>(value)
            .expect_err("unknown top-level field must fail closed");
        assert!(
            error.to_string().contains("unknown field"),
            "unexpected error for {field}: {error}"
        );
    }
}

#[test]
fn external_record_rejects_model_semantics_fields() {
    for field in [
        "coordinates",
        "model_ref",
        "collection",
        "write_instructions",
    ] {
        let mut value = serialized();
        value["records"][0][field] = json!({"scene": "sales"});
        serde_json::from_value::<ExternalPackage>(value)
            .expect_err("unknown record field must fail closed");
    }
}

#[test]
fn unknown_external_profile_fails_closed() {
    let mut value = serialized();
    value["records"][0]["profile"] = json!("extension_record");
    let error = serde_json::from_value::<ExternalPackage>(value)
        .expect_err("unknown profile must fail closed");
    assert!(!error.to_string().is_empty());
}

#[test]
fn unknown_external_phase_fails_closed() {
    let mut value = serialized();
    value["phase"] = json!("sideways");
    serde_json::from_value::<ExternalPackage>(value).expect_err("unknown phase must fail closed");
}

#[test]
fn bound_records_cannot_masquerade_as_external_records() {
    let mut value = serde_json::to_value(common::bound_package()).expect("serialize");
    value["records"][0]["profile"] = json!("provider_record");
    serde_json::from_value::<BoundPackage>(value)
        .expect_err("bound profile mismatch must fail closed");
}

#[test]
fn external_records_require_stable_identity_and_idempotency_keys() {
    let mut package = external_package();
    if let runtime_contract::exchange::ExternalRecord::ProviderRecord(record) =
        &mut package.records[0]
    {
        record.record_key = String::new();
        record.idempotency_key = String::new();
    }

    let report = package
        .validate()
        .expect_err("missing identity must be rejected");
    let codes: Vec<_> = report.issues.iter().map(|issue| issue.code).collect();
    assert!(codes.contains(&ValidationCode::MissingField));
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.field_path.as_deref() == Some("records[0].record_key")));
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.field_path.as_deref() == Some("records[0].idempotency_key")));
}

#[test]
fn external_package_rejects_unknown_contract_version() {
    let mut package = external_package();
    package.contract_version = "0.9.0".to_owned();

    let report = package
        .validate()
        .expect_err("unknown contract version must fail closed");
    assert_eq!(
        report.issues[0].code,
        ValidationCode::InvalidContractVersion
    );
    assert_eq!(
        report.issues[0].field_path.as_deref(),
        Some("contract_version")
    );
    assert_eq!(package.contract_version, "0.9.0");
}

#[test]
fn observed_package_rejects_empty_records_identity_before_phase_defaults() {
    let mut package = external_package();
    package.package_id = String::new();
    package.contract_version = CONTRACT_VERSION.to_owned();

    let codes = errors(&package);
    assert!(codes.contains(&ValidationCode::MissingField));
}
