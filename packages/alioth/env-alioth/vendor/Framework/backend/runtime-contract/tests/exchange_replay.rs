mod common;

use common::{bound_package, external_package, provider_record};
use runtime_contract::exchange::{BoundPackage, ExternalPackage, ExternalRecord, ValidationCode};
use serde_json::Value;

fn identity(package: &ExternalPackage) -> Vec<(String, String)> {
    package
        .records
        .iter()
        .map(|record| {
            (
                record.record_key().to_owned(),
                record.idempotency_key().to_owned(),
            )
        })
        .collect()
}

#[test]
fn duplicate_delivery_preserves_identity_and_bytes() {
    let first = external_package();
    let encoded = first.to_deterministic_json().expect("serialize");

    let replayed: ExternalPackage = serde_json::from_str(&encoded).expect("decode");
    assert_eq!(identity(&replayed), identity(&first));
    assert_eq!(
        replayed.to_deterministic_json().expect("serialize"),
        encoded
    );
}

#[test]
fn replayed_source_key_order_does_not_change_identity() {
    let encoded = external_package()
        .to_deterministic_json()
        .expect("serialize");
    let value: Value = serde_json::from_str(&encoded).expect("decode");
    let mut reordered = serde_json::Map::new();
    let mut keys: Vec<_> = value.as_object().expect("object").keys().cloned().collect();
    keys.reverse();
    for key in keys {
        reordered.insert(key.clone(), value[&key].clone());
    }

    let replayed: ExternalPackage =
        serde_json::from_value(Value::Object(reordered)).expect("decode");
    assert_eq!(identity(&replayed), identity(&external_package()));
    assert_eq!(
        replayed.to_deterministic_json().expect("serialize"),
        encoded
    );
}

#[test]
fn duplicate_replay_keys_fail_closed() {
    let mut duplicate_record = external_package();
    duplicate_record.records = vec![
        ExternalRecord::ProviderRecord(provider_record("same")),
        ExternalRecord::ProviderRecord(provider_record("same")),
    ];
    assert!(duplicate_record
        .validate()
        .expect_err("duplicate record key must fail")
        .issues
        .iter()
        .any(|issue| issue.code == ValidationCode::DuplicateRecordKey));

    let mut first = provider_record("r-1");
    let mut second = provider_record("r-2");
    second.idempotency_key = first.idempotency_key.clone();
    first.record_key = "r-1".to_owned();
    let mut duplicate_idempotency = external_package();
    duplicate_idempotency.records = vec![
        ExternalRecord::ProviderRecord(first),
        ExternalRecord::ProviderRecord(second),
    ];
    assert!(duplicate_idempotency
        .validate()
        .expect_err("duplicate idempotency key must fail")
        .issues
        .iter()
        .any(|issue| issue.code == ValidationCode::DuplicateIdempotencyKey));
}

#[test]
fn model_upgrade_replay_keeps_old_binding_and_creates_new_one() {
    let old = bound_package();
    let mut upgraded = old.clone();
    upgraded.package_id = "bound-pkg-2".to_owned();
    upgraded.model_version = "2027.01.1".to_owned();

    old.validate().expect("old binding stays valid");
    upgraded.validate().expect("upgraded binding is valid");

    let old_encoded = old.to_deterministic_json().expect("serialize");
    let upgraded_encoded = upgraded.to_deterministic_json().expect("serialize");
    assert_ne!(old_encoded, upgraded_encoded);

    let decoded_old: BoundPackage = serde_json::from_str(&old_encoded).expect("decode");
    assert_eq!(decoded_old.model_version, "2026.12.1");
    assert_eq!(decoded_old.package_id, "bound-pkg-1");
    assert_eq!(
        decoded_old.observed_package_id,
        upgraded.observed_package_id
    );
}
