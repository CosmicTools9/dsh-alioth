mod common;

use std::collections::BTreeMap;

use common::{external_package, field_binding, provider_record, raw_ref};
use runtime_contract::exchange::{
    ExternalPackage, ExternalRecord, ExternalValue, FieldBinding, TypedValue, ValidationCode,
};
use serde_json::Value;

fn codes(package: &ExternalPackage) -> Vec<ValidationCode> {
    package
        .validate()
        .expect_err("package must be rejected")
        .issues
        .into_iter()
        .map(|issue| issue.code)
        .collect()
}

#[test]
fn duplicate_record_keys_are_rejected() {
    let mut package = external_package();
    package.records = vec![
        ExternalRecord::ProviderRecord(provider_record("same")),
        ExternalRecord::ProviderRecord(provider_record("same")),
    ];

    assert!(codes(&package).contains(&ValidationCode::DuplicateRecordKey));
}

#[test]
fn duplicate_idempotency_keys_are_rejected() {
    let mut first = provider_record("r-1");
    let mut second = provider_record("r-2");
    second.idempotency_key = first.idempotency_key.clone();
    first.record_key = "r-1".to_owned();

    let mut package = external_package();
    package.records = vec![
        ExternalRecord::ProviderRecord(first),
        ExternalRecord::ProviderRecord(second),
    ];

    let codes = codes(&package);
    assert!(codes.contains(&ValidationCode::DuplicateIdempotencyKey));
    assert!(!codes.contains(&ValidationCode::DuplicateRecordKey));
}

#[test]
fn invalid_hash_format_is_rejected() {
    let mut record = provider_record("r-1");
    let mut broken = raw_ref("hello");
    broken.sha256 = "ABC".to_owned();
    record.raw_ref = Some(broken);

    let mut package = external_package();
    package.records = vec![ExternalRecord::ProviderRecord(record)];
    assert!(codes(&package).contains(&ValidationCode::InvalidHash));
}

#[test]
fn raw_ref_inline_hash_must_match_the_payload() {
    let record = provider_record("r-1");
    let mut package = external_package();
    package.records = vec![ExternalRecord::ProviderRecord(record)];

    let mut value = serde_json::to_value(&package).expect("serialize");
    value["records"][0]["raw_ref"]["inline_payload"] = Value::String("different".to_owned());

    let tampered: ExternalPackage = serde_json::from_value(value).expect("parse");
    let report = tampered.validate().expect_err("hash mismatch must fail");
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.code == ValidationCode::HashMismatch));
}

#[test]
fn identifiers_are_strings_in_json() {
    let mut package = external_package();
    if let ExternalRecord::ProviderRecord(record) = &mut package.records[0] {
        record.fields.insert(
            "customer_id".to_owned(),
            ExternalValue::Id("9007199254740993".to_owned()),
        );
        record.fields.insert(
            "big_integer".to_owned(),
            ExternalValue::Integer("9223372036854775807".to_owned()),
        );
    }
    package.validate().expect("valid package");

    let value = serde_json::to_value(&package).expect("serialize");
    assert_ids_are_strings(&value, "$", false);

    // The ID precision-sensitive payload survives a JSON round trip as a string.
    assert_eq!(value["records"][0]["fields"]["customer_id"]["kind"], "id");
    assert_eq!(
        value["records"][0]["fields"]["customer_id"]["value"],
        "9007199254740993"
    );
}

fn assert_ids_are_strings(value: &Value, path: &str, in_external_fields: bool) {
    match value {
        Value::Object(map) => {
            if let (Some(Value::String(kind)), Some(payload)) = (map.get("kind"), map.get("value"))
            {
                if matches!(
                    kind.as_str(),
                    "id" | "integer" | "decimal" | "date" | "timestamp"
                ) {
                    assert!(
                        payload.is_string(),
                        "{path}.value must carry {kind} as a JSON string, got {payload:?}"
                    );
                }
            }
            for (key, child) in map {
                let is_id_key = key == "id"
                    || key.ends_with("_id")
                    || matches!(
                        key.as_str(),
                        "record_key"
                            | "idempotency_key"
                            | "external_record_key"
                            | "package_id"
                            | "observed_package_id"
                    )
                    || key == "code"
                    || key.ends_with("_code")
                    || key == "sha256"
                    || key.ends_with("_hash");
                if is_id_key && !in_external_fields {
                    assert!(
                        child.is_null() || child.is_string(),
                        "{path}.{key} must be a JSON string or null, got {child:?}"
                    );
                }
                assert_ids_are_strings(
                    child,
                    &format!("{path}.{key}"),
                    in_external_fields || key == "fields",
                );
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                assert_ids_are_strings(item, &format!("{path}[{index}]"), in_external_fields);
            }
        }
        _ => {}
    }
}

#[test]
fn deterministic_encoding_ignores_field_insertion_order() {
    let mut first = provider_record("r-1");
    first.fields = BTreeMap::from([
        ("a".to_owned(), ExternalValue::String("1".to_owned())),
        ("b".to_owned(), ExternalValue::String("2".to_owned())),
        ("c".to_owned(), ExternalValue::String("3".to_owned())),
    ]);
    let mut second = provider_record("r-1");
    second.fields = BTreeMap::from([
        ("c".to_owned(), ExternalValue::String("3".to_owned())),
        ("a".to_owned(), ExternalValue::String("1".to_owned())),
        ("b".to_owned(), ExternalValue::String("2".to_owned())),
    ]);

    let mut package_a = external_package();
    package_a.records = vec![ExternalRecord::ProviderRecord(first)];
    let mut package_b = external_package();
    package_b.records = vec![ExternalRecord::ProviderRecord(second)];

    assert_eq!(
        package_a.to_deterministic_json().expect("serialize"),
        package_b.to_deterministic_json().expect("serialize")
    );
}

#[test]
fn deterministic_encoding_ignores_source_json_key_order() {
    let package = external_package();
    let encoded = package.to_deterministic_json().expect("serialize");
    let value: Value = serde_json::from_str(&encoded).expect("decode");

    let mut reordered = serde_json::Map::new();
    let mut keys: Vec<_> = value.as_object().expect("object").keys().cloned().collect();
    keys.reverse();
    for key in keys {
        reordered.insert(key.clone(), value[&key].clone());
    }

    let decoded: ExternalPackage =
        serde_json::from_value(Value::Object(reordered)).expect("reordered decode");
    assert_eq!(decoded.to_deterministic_json().expect("serialize"), encoded);
}

#[test]
fn typed_values_are_explicitly_tagged_strings() {
    let mut field = field_binding();
    field.value = TypedValue::Decimal("12.30".to_owned());
    let value = serde_json::to_value(&field).expect("serialize");
    assert_eq!(value["value"]["kind"], "decimal");
    assert_eq!(value["value"]["value"], "12.30");

    field.value = TypedValue::Id("9007199254740993".to_owned());
    let value = serde_json::to_value(&field).expect("serialize");
    assert_eq!(value["value"]["kind"], "id");
    assert_eq!(value["value"]["value"], "9007199254740993");
}

#[test]
fn invalid_typed_values_are_rejected() {
    let mut record = common::business_record("r-1");
    record.fields[0].value = TypedValue::Decimal("12.".to_owned());
    let mut package = common::bound_package();
    package.records = vec![runtime_contract::exchange::BoundRecord::BusinessRecord(
        record,
    )];
    assert!(package
        .validate()
        .expect_err("bad decimal must fail")
        .issues
        .iter()
        .any(|issue| issue.code == ValidationCode::InvalidValue));
}

#[test]
fn confidence_must_stay_within_unit_interval() {
    let mut record = common::business_record("r-1");
    record.binding.evidence[0].confidence = Some(1.5);
    let mut package = common::bound_package();
    package.records = vec![runtime_contract::exchange::BoundRecord::BusinessRecord(
        record,
    )];

    assert!(package
        .validate()
        .expect_err("confidence out of range must fail")
        .issues
        .iter()
        .any(|issue| issue.code == ValidationCode::InvalidConfidence));
}

#[test]
fn unknown_typed_value_kind_fails_closed() {
    let mut value = serde_json::to_value(FieldBinding {
        field: field_binding().field,
        value: TypedValue::String("x".to_owned()),
        evidence: Vec::new(),
    })
    .expect("serialize");
    value["value"]["kind"] = Value::String("expression".to_owned());
    serde_json::from_value::<FieldBinding>(value).expect_err("unknown kind must fail closed");
}

#[test]
fn unknown_external_value_kind_fails_closed() {
    let mut value = serde_json::to_value(provider_record("r-1")).expect("serialize");
    value["fields"]["name"] = serde_json::json!({"kind": "rdf", "value": "x"});
    serde_json::from_value::<runtime_contract::exchange::ProviderRecord>(value)
        .expect_err("unknown external value kind must fail closed");
}

#[test]
fn tagged_values_reject_unknown_additional_keys() {
    assert_eq!(
        serde_json::from_str::<TypedValue>(r#"{"kind":"null"}"#).expect("valid null"),
        TypedValue::Null
    );
    assert_eq!(
        serde_json::from_str::<ExternalValue>(r#"{"kind":"null"}"#).expect("valid null"),
        ExternalValue::Null
    );

    for payload in [
        r#"{"kind":"null","extensions":{}}"#,
        r#"{"kind":"null","value":null}"#,
        r#"{"kind":"string","value":"x","extensions":{}}"#,
    ] {
        serde_json::from_str::<TypedValue>(payload)
            .expect_err("TypedValue must reject unknown additional keys");
        serde_json::from_str::<ExternalValue>(payload)
            .expect_err("ExternalValue must reject unknown additional keys");
    }
}

#[test]
fn provider_record_without_raw_ref_requires_content_hash() {
    let mut record = provider_record("r-1");
    record.raw_ref = None;
    record.content_hash = None;

    let mut package = external_package();
    package.records = vec![ExternalRecord::ProviderRecord(record)];
    let report = package
        .validate()
        .expect_err("record without raw_ref or content_hash must fail");
    assert!(report.issues.iter().any(|issue| {
        issue.code == ValidationCode::MissingField
            && issue.field_path.as_deref() == Some("records[0].content_hash")
    }));
}

#[test]
fn provider_record_content_hash_detects_field_tampering() {
    let mut record = provider_record("r-1");
    record.raw_ref = None;
    record.content_hash = Some(record.canonical_content_hash());

    let mut package = external_package();
    package.records = vec![ExternalRecord::ProviderRecord(record.clone())];
    package
        .validate()
        .expect("canonical field hash is accepted without raw_ref");

    record.fields.insert(
        "amount".to_owned(),
        ExternalValue::Decimal("99.99".to_owned()),
    );
    package.records = vec![ExternalRecord::ProviderRecord(record)];
    assert!(codes(&package).contains(&ValidationCode::HashMismatch));
}

#[test]
fn issues_are_scoped_to_the_offending_record_key() {
    let mut broken = provider_record("broken");
    broken.source.external_id = String::new();
    let mut package = external_package();
    package.records = vec![ExternalRecord::ProviderRecord(broken)];

    let report = package.validate().expect_err("broken source must fail");
    let issue = report
        .issues
        .iter()
        .find(|issue| issue.field_path.as_deref() == Some("records[0].source.external_id"))
        .expect("scoped issue");
    assert_eq!(issue.record_key.as_deref(), Some("broken"));
}
