//! 端到端组合精化证书测试：只经 `runtime_contract` 公共 API 验收。

use runtime_contract::refinement::{
    BalanceTransition, EndToEndRefinementCertificate, FieldBinding, FieldBindingCertificate,
    LockKind, MaterializationCertificate, ObservedRefreshCertificate, ObservedRefreshEvent,
    SnapshotIdentityCertificate, TransferCertificate, UnlockResult,
};
use rust_decimal::Decimal;

fn d(value: i64) -> Decimal {
    Decimal::from(value)
}

fn binding(
    digest: &'static str,
) -> FieldBinding<&'static str, &'static str, &'static str, &'static str, &'static str> {
    FieldBinding {
        namespace: "ns-inventory",
        coordinates: "inventory.qty.field",
        credential: "cred-plan",
        fact_source: "fact-observed",
        fact_digest: digest,
    }
}

fn production_snapshot() -> SnapshotIdentityCertificate {
    SnapshotIdentityCertificate::new("snapshot-a".to_owned(), "snapshot-a".to_owned())
}

fn production_refresh_events() -> Vec<ObservedRefreshEvent> {
    vec![
        ObservedRefreshEvent::Lock(LockKind::Plan),
        ObservedRefreshEvent::BeginTx(LockKind::Plan),
        ObservedRefreshEvent::Refresh,
        ObservedRefreshEvent::Commit,
        ObservedRefreshEvent::Unlock {
            lane: LockKind::Plan,
            result: UnlockResult::Ok,
        },
    ]
}

/// 按生产显式刷新接缝的观测形态构造组合证书。
fn production_seam_certificate() -> EndToEndRefinementCertificate {
    let snapshot = production_snapshot();
    let existing = binding("digest-a");
    let incoming = binding("digest-a");
    EndToEndRefinementCertificate::new(
        BalanceTransition {
            before: d(10),
            income: d(5),
            outgo: d(3),
            after: d(12),
        },
        TransferCertificate {
            source_before: d(10),
            source_after: d(5),
            dest_before: d(2),
            dest_after: d(7),
            income: d(5),
            outgo: d(5),
        },
        MaterializationCertificate {
            incremental: d(18),
            fully_recomputed: d(18),
        },
        snapshot.clone(),
        ObservedRefreshCertificate::new(LockKind::Plan, snapshot, production_refresh_events()),
        FieldBindingCertificate::new(&existing, &incoming),
    )
}

#[test]
fn all_valid_components_produce_valid_end_to_end_certificate() {
    let certificate = production_seam_certificate();
    assert!(certificate.balance.is_valid());
    assert!(certificate.transfer.is_valid());
    assert!(certificate.materialization.is_valid());
    assert!(certificate.snapshot_identity.is_valid());
    assert!(certificate.observed_refresh.is_valid());
    assert!(certificate.field_binding.valid());
    assert!(certificate.is_valid());
}

#[test]
fn each_component_failure_rejects_whole_certificate() {
    let base = production_seam_certificate();
    assert!(base.is_valid());

    let mut invalid_balance = base.clone();
    invalid_balance.balance.after = d(11);
    assert!(!invalid_balance.balance.is_valid());
    assert!(!invalid_balance.is_valid());

    let mut invalid_transfer = base.clone();
    invalid_transfer.transfer.dest_after = d(6);
    assert!(!invalid_transfer.transfer.is_valid());
    assert!(!invalid_transfer.is_valid());

    let mut invalid_materialization = base.clone();
    invalid_materialization.materialization.fully_recomputed = d(19);
    assert!(!invalid_materialization.materialization.is_valid());
    assert!(!invalid_materialization.is_valid());

    let mut invalid_snapshot_identity = base.clone();
    invalid_snapshot_identity.snapshot_identity.after = "snapshot-b".to_owned();
    assert!(!invalid_snapshot_identity.snapshot_identity.is_valid());
    assert!(!invalid_snapshot_identity.is_valid());

    let mut invalid_observed_refresh = base.clone();
    invalid_observed_refresh.observed_refresh.events.pop();
    assert!(!invalid_observed_refresh.observed_refresh.is_valid());
    assert!(!invalid_observed_refresh.is_valid());

    let mut invalid_field_binding = base.clone();
    let existing = binding("digest-a");
    let conflicting = binding("digest-b");
    invalid_field_binding.field_binding = FieldBindingCertificate::new(&existing, &conflicting);
    assert!(!invalid_field_binding.field_binding.valid());
    assert!(!invalid_field_binding.is_valid());
}

#[test]
fn double_entry_transfer_helper_builds_valid_certificate_and_composes() {
    let transfer = TransferCertificate::try_from_double_entry(d(10), d(2), d(5), d(5))
        .expect("balanced double-entry valuation must build a transfer certificate");
    assert_eq!(transfer.source_before, d(10));
    assert_eq!(transfer.source_after, d(5));
    assert_eq!(transfer.dest_before, d(2));
    assert_eq!(transfer.dest_after, d(7));
    assert_eq!(transfer.income, d(5));
    assert_eq!(transfer.outgo, d(5));
    assert!(transfer.is_valid());

    let base = production_seam_certificate();
    assert!(base.is_valid());
    let composed = base
        .clone()
        .try_with_double_entry_transfer(d(20), d(5), d(8), d(8))
        .expect("balanced double-entry valuation must compose into the end-to-end certificate");
    assert_eq!(composed.transfer.source_before, d(20));
    assert_eq!(composed.transfer.source_after, d(12));
    assert_eq!(composed.transfer.dest_before, d(5));
    assert_eq!(composed.transfer.dest_after, d(13));
    assert_eq!(composed.transfer.income, d(8));
    assert_eq!(composed.transfer.outgo, d(8));
    assert!(composed.transfer.is_valid());
    assert!(composed.is_valid());
    assert_eq!(composed.balance, base.balance);
    assert_eq!(composed.materialization, base.materialization);
    assert_eq!(composed.snapshot_identity, base.snapshot_identity);
    assert_eq!(composed.observed_refresh, base.observed_refresh);
    assert_eq!(composed.field_binding, base.field_binding);
}

#[test]
fn double_entry_transfer_helper_fails_closed_on_unbalanced_tampering_and_overflow() {
    // Unbalanced debit/credit valuation is rejected, never auto-balanced.
    assert_eq!(
        TransferCertificate::try_from_double_entry(d(10), d(2), d(5), d(4)),
        None
    );
    assert!(production_seam_certificate()
        .try_with_double_entry_transfer(d(10), d(2), d(5), d(4))
        .is_none());

    // Checked Decimal arithmetic: overflow under/over bounds returns None, no panic.
    assert_eq!(
        TransferCertificate::try_from_double_entry(Decimal::MIN, d(0), d(1), d(1)),
        None
    );
    assert_eq!(
        TransferCertificate::try_from_double_entry(d(0), Decimal::MAX, d(1), d(1)),
        None
    );
    assert!(production_seam_certificate()
        .try_with_double_entry_transfer(Decimal::MIN, d(0), d(1), d(1))
        .is_none());

    // Tampering either the built transfer or the composed certificate fails closed.
    let mut tampered_transfer = TransferCertificate::try_from_double_entry(d(10), d(2), d(5), d(5))
        .expect("balanced double-entry valuation must build a transfer certificate");
    tampered_transfer.dest_after = d(6);
    assert!(!tampered_transfer.is_valid());

    let mut tampered_composed = production_seam_certificate()
        .try_with_double_entry_transfer(d(10), d(2), d(5), d(5))
        .expect("balanced double-entry valuation must compose");
    assert!(tampered_composed.is_valid());
    tampered_composed.transfer.outgo = d(4);
    assert!(!tampered_composed.transfer.is_valid());
    assert!(!tampered_composed.is_valid());

    let mut tampered_other_component = production_seam_certificate()
        .try_with_double_entry_transfer(d(10), d(2), d(5), d(5))
        .expect("balanced double-entry valuation must compose");
    tampered_other_component.balance.after = d(13);
    assert!(!tampered_other_component.is_valid());
}

#[test]
fn production_seam_shape_accepts_observation_and_fails_closed_on_tampering() {
    let mut certificate = production_seam_certificate();
    assert!(certificate.is_valid());

    certificate.snapshot_identity.before = "snapshot-other".to_owned();
    assert!(!certificate.is_valid());

    let mut certificate = production_seam_certificate();
    certificate.observed_refresh.snapshot.after = "snapshot-other".to_owned();
    assert!(!certificate.is_valid());

    let mut certificate = production_seam_certificate();
    certificate
        .observed_refresh
        .events
        .insert(1, ObservedRefreshEvent::Lock(LockKind::Plan));
    assert!(!certificate.is_valid());
}
