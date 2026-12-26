mod common;

use common::{bound_package, evidence, exchange_act, gap, producer};
use runtime_contract::exchange::{
    sha256_hex, BindingStatus, ExchangeAct, ExchangeActState, ExchangeDirection, MappingGapReason,
    ValidationCode, CONTRACT_VERSION,
};

fn codes(act: &ExchangeAct) -> Vec<ValidationCode> {
    act.validate()
        .expect_err("act must be rejected")
        .issues
        .into_iter()
        .map(|issue| issue.code)
        .collect()
}

fn bound_act() -> ExchangeAct {
    let mut act = exchange_act();
    act.state = ExchangeActState::Bound;
    act.model_version = Some("2026.12.1".to_owned());
    act.bound_package_id = Some("bound-pkg-1".to_owned());
    act.consumer = Some(producer());
    act.binding_status = Some(BindingStatus::Bound);
    act.provenance.evidence = vec![evidence()];
    act
}

fn projected_act() -> ExchangeAct {
    let mut act = bound_act();
    act.direction = ExchangeDirection::Outbound;
    act.state = ExchangeActState::Projected;
    act.projected_package_id = Some("projected-pkg-1".to_owned());
    act
}

fn committed_inbound_act() -> ExchangeAct {
    let mut act = bound_act();
    act.state = ExchangeActState::Committed;
    act
}

fn committed_outbound_act() -> ExchangeAct {
    let mut act = projected_act();
    act.state = ExchangeActState::Committed;
    act
}

#[test]
fn observed_act_round_trips_deterministically() {
    let act = exchange_act();
    act.validate().expect("valid observed act");

    let encoded = act.to_deterministic_json().expect("serialize");
    let decoded: ExchangeAct = serde_json::from_str(&encoded).expect("deserialize");

    assert_eq!(decoded, act);
    assert_eq!(decoded.to_deterministic_json().expect("serialize"), encoded);
    assert!(!encoded.contains('\n'));
}

#[test]
fn bound_act_requires_model_lineage_consumer_and_evidence() {
    let mut act = bound_act();
    act.model_version = None;
    assert!(codes(&act).contains(&ValidationCode::MissingField));

    let mut act = bound_act();
    act.bound_package_id = None;
    assert!(codes(&act).contains(&ValidationCode::MissingField));

    let mut act = bound_act();
    act.consumer = None;
    assert!(codes(&act).contains(&ValidationCode::MissingField));

    let mut act = bound_act();
    act.provenance.evidence.clear();
    assert!(codes(&act).contains(&ValidationCode::MissingEvidence));
}

#[test]
fn direction_and_state_are_phase_isolated() {
    let mut inbound_projected = projected_act();
    inbound_projected.direction = ExchangeDirection::Inbound;
    assert!(codes(&inbound_projected).contains(&ValidationCode::InvalidPhase));

    let mut outbound_observed = exchange_act();
    outbound_observed.direction = ExchangeDirection::Outbound;
    assert!(codes(&outbound_observed).contains(&ValidationCode::InvalidPhase));
}

#[test]
fn observed_act_rejects_binding_lineage_and_outcome() {
    for field in ["model_version", "binding_status"] {
        let mut act = exchange_act();
        match field {
            "model_version" => act.model_version = Some("2026.12.1".to_owned()),
            _ => act.binding_status = Some(BindingStatus::Bound),
        }
        assert!(
            codes(&act).contains(&ValidationCode::InvalidPhase),
            "observed act must reject {field}"
        );
    }
}

#[test]
fn bound_act_rejects_projected_lineage() {
    let mut act = bound_act();
    act.projected_package_id = Some("projected-pkg-1".to_owned());
    assert!(codes(&act).contains(&ValidationCode::InvalidPhase));
}

#[test]
fn bound_act_rejects_rejected_outcome() {
    let mut act = bound_act();
    act.binding_status = Some(BindingStatus::Rejected);
    act.gaps.push(gap(MappingGapReason::AmbiguousCandidate));
    assert!(codes(&act).contains(&ValidationCode::BindingStatusMismatch));
}

#[test]
fn committed_act_requires_bound_outcome() {
    let mut partial = committed_inbound_act();
    partial.binding_status = Some(BindingStatus::Partial);
    partial.gaps.push(gap(MappingGapReason::AmbiguousCandidate));
    assert!(codes(&partial).contains(&ValidationCode::BindingStatusMismatch));

    let mut missing = committed_inbound_act();
    missing.binding_status = None;
    assert!(codes(&missing).contains(&ValidationCode::BindingStatusMismatch));
}

#[test]
fn outbound_committed_act_requires_projected_package() {
    let mut act = committed_outbound_act();
    act.projected_package_id = None;
    assert!(codes(&act).contains(&ValidationCode::MissingField));
}

#[test]
fn rejected_act_supports_pre_and_post_binding_forms() {
    let mut pre = exchange_act();
    pre.state = ExchangeActState::Rejected;
    pre.consumer = Some(producer());
    pre.validate().expect("pre-binding rejection is valid");

    let mut post = bound_act();
    post.state = ExchangeActState::Rejected;
    post.binding_status = Some(BindingStatus::Rejected);
    post.gaps.push(gap(MappingGapReason::AmbiguousCandidate));
    post.validate().expect("post-binding rejection is valid");
}

#[test]
fn rejected_act_rejects_partial_lineage() {
    let mut act = bound_act();
    act.state = ExchangeActState::Rejected;
    act.binding_status = None;
    assert!(codes(&act).contains(&ValidationCode::BindingStatusMismatch));
}

#[test]
fn act_identity_fields_are_fail_closed() {
    let mut empty_id = exchange_act();
    empty_id.exchange_id.clear();
    assert!(codes(&empty_id).contains(&ValidationCode::MissingField));

    let mut empty_idempotency = exchange_act();
    empty_idempotency.idempotency_key.clear();
    assert!(codes(&empty_idempotency).contains(&ValidationCode::MissingField));

    let mut empty_namespace = exchange_act();
    empty_namespace.namespace.clear();
    assert!(codes(&empty_namespace).contains(&ValidationCode::MissingField));

    let mut missing_observed = exchange_act();
    missing_observed.observed_package_id = None;
    assert!(codes(&missing_observed).contains(&ValidationCode::MissingField));

    let mut missing_sources = exchange_act();
    missing_sources.provenance.source_refs.clear();
    assert!(codes(&missing_sources).contains(&ValidationCode::MissingField));

    let mut bad_hash = exchange_act();
    bad_hash.content_hash = "not-a-hash".to_owned();
    assert!(codes(&bad_hash).contains(&ValidationCode::InvalidHash));

    let mut gaps_without_status = exchange_act();
    gaps_without_status
        .gaps
        .push(gap(MappingGapReason::AmbiguousCandidate));
    assert!(codes(&gaps_without_status).contains(&ValidationCode::BindingStatusMismatch));
}

#[test]
fn act_requires_current_contract_version() {
    for version in ["1.0.0", "2.0.0"] {
        let mut act = exchange_act();
        act.contract_version = version.to_owned();
        assert!(
            codes(&act).contains(&ValidationCode::InvalidContractVersion),
            "{version} must be rejected"
        );
    }
}

#[test]
fn content_hash_can_cover_the_bound_package_bytes() {
    let package = bound_package();
    let bytes = package.to_deterministic_json().expect("serialize package");
    let mut act = committed_inbound_act();
    act.content_hash = sha256_hex(bytes.as_bytes());
    assert_eq!(act.contract_version, CONTRACT_VERSION);
    act.validate()
        .expect("content hash over bound package is valid");
}
