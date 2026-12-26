mod common;

use common::{bound_package, business_record, knowledge_unit, producer};
use runtime_contract::exchange::{
    BindingStatus, BoundPackage, BoundRecord, MappingGapReason, RevisionRef, ValidationCode,
};

fn package_with(record: BoundRecord) -> BoundPackage {
    let mut package = bound_package();
    package.records = vec![record];
    package
}

fn codes(package: &BoundPackage) -> Vec<ValidationCode> {
    package
        .validate()
        .expect_err("package must be rejected")
        .issues
        .into_iter()
        .map(|issue| issue.code)
        .collect()
}

#[test]
fn complete_binding_requires_model_evidence() {
    let mut record = business_record("r-1");
    record.binding.evidence.clear();

    let package = package_with(BoundRecord::BusinessRecord(record));
    assert!(codes(&package).contains(&ValidationCode::MissingEvidence));
}

#[test]
fn complete_binding_rejects_blocking_gaps() {
    let mut record = business_record("r-1");
    record
        .binding
        .gaps
        .push(common::gap(MappingGapReason::CoordinateUnverified));

    let package = package_with(BoundRecord::BusinessRecord(record));
    assert!(codes(&package).contains(&ValidationCode::BlockingGap));
}

#[test]
fn complete_binding_requires_field_and_relation_evidence() {
    let mut record = business_record("r-1");
    record.fields[0].evidence.clear();
    let package = package_with(BoundRecord::BusinessRecord(record));
    assert!(codes(&package).contains(&ValidationCode::MissingEvidence));

    let mut record = business_record("r-1");
    record.relations[0].evidence.clear();
    let package = package_with(BoundRecord::BusinessRecord(record));
    assert!(codes(&package).contains(&ValidationCode::MissingEvidence));
}

#[test]
fn non_bound_statuses_must_disclose_gaps() {
    for status in [
        BindingStatus::Partial,
        BindingStatus::Unresolved,
        BindingStatus::Rejected,
    ] {
        let mut record = business_record("r-1");
        record.binding.status = status;
        let package = package_with(BoundRecord::BusinessRecord(record));
        assert!(
            codes(&package).contains(&ValidationCode::BindingStatusMismatch),
            "{status:?} without gaps must be rejected"
        );
    }
}

#[test]
fn partial_binding_with_gaps_is_representable() {
    let mut record = business_record("r-1");
    record.binding.status = BindingStatus::Partial;
    record
        .binding
        .gaps
        .push(common::gap(MappingGapReason::CoordinateVersionMismatch));

    package_with(BoundRecord::BusinessRecord(record))
        .validate()
        .expect("partial binding with a gap is valid");
}

#[test]
fn seed_managed_target_is_an_explicit_public_gap() {
    let value = serde_json::to_value(common::gap(MappingGapReason::SeedManagedTarget))
        .expect("serialize gap");
    assert_eq!(value["reason"], "seed_managed_target");
}

#[test]
fn field_binding_must_name_a_model_field() {
    let mut record = business_record("r-1");
    record.fields[0].field.field = None;

    let package = package_with(BoundRecord::BusinessRecord(record));
    assert!(codes(&package).contains(&ValidationCode::MissingField));
    assert!(package
        .validate()
        .expect_err("missing field must fail")
        .issues
        .iter()
        .any(|issue| issue.field_path.as_deref() == Some("records[0].fields[0].field.field")));
}

#[test]
fn relation_binding_requires_name_targets_and_evidence() {
    let mut record = business_record("r-1");
    record.relations[0].relation = String::new();
    record.relations[0].targets.clear();
    let package = package_with(BoundRecord::BusinessRecord(record));
    let issues = package
        .validate()
        .expect_err("broken relation must fail")
        .issues;
    assert!(issues
        .iter()
        .any(|issue| issue.field_path.as_deref() == Some("records[0].relations[0].relation")));
    assert!(issues
        .iter()
        .any(|issue| issue.field_path.as_deref() == Some("records[0].relations[0].targets")));
}

#[test]
fn bound_package_requires_model_version_and_lineage() {
    let mut package = bound_package();
    package.model_version = String::new();
    package.observed_package_id = String::new();

    let report = package.validate().expect_err("missing lineage must fail");
    let fields: Vec<_> = report
        .issues
        .iter()
        .filter_map(|issue| issue.field_path.as_deref())
        .collect();
    assert!(fields.contains(&"model_version"));
    assert!(fields.contains(&"observed_package_id"));
}

#[test]
fn rebinding_after_model_upgrade_creates_a_new_package() {
    let old = bound_package();

    let mut new = old.clone();
    new.package_id = "bound-pkg-2".to_owned();
    new.model_version = "2027.01.1".to_owned();
    new.producer = producer();

    old.validate().expect("old binding remains valid");
    new.validate().expect("new binding is valid");
    assert_eq!(old.observed_package_id, new.observed_package_id);
    assert_ne!(old.model_version, new.model_version);
    assert_eq!(old.model_version, "2026.12.1");
    assert_eq!(old.package_id, "bound-pkg-1");
}

#[test]
fn knowledge_revision_anchor_must_match_the_code() {
    let mut unit = knowledge_unit("k-1");
    unit.previous_key = Some(RevisionRef {
        code: "fixture.other.001".to_owned(),
        content_hash: common::hash("hello"),
    });

    let package = package_with(BoundRecord::KnowledgeUnit(unit));
    let report = package.validate().expect_err("anchor mismatch must fail");
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.code == ValidationCode::InvalidRevisionAnchor));
}

#[test]
fn knowledge_unit_content_hash_must_match_body() {
    let mut unit = knowledge_unit("k-1");
    unit.body = "changed".to_owned();

    let package = package_with(BoundRecord::KnowledgeUnit(unit));
    let report = package.validate().expect_err("hash mismatch must fail");
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.code == ValidationCode::HashMismatch));
}

#[test]
fn valid_revision_anchor_is_accepted() {
    let mut unit = knowledge_unit("k-1");
    unit.previous_key = Some(RevisionRef {
        code: "fixture.law.001".to_owned(),
        content_hash: common::hash("previous"),
    });

    package_with(BoundRecord::KnowledgeUnit(unit))
        .validate()
        .expect("valid external revision anchor is accepted");
}
