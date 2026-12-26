use runtime_contract::refinement::{
    DomainCoverageCertificate, ExchangeDomain, FieldBinding, FieldBindingCertificate,
    MvRefreshCertificate, SnapshotExecutionCertificate, SnapshotIdentityCertificate, SnapshotState,
    SnapshotStep,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Conformance {
    field: Vec<FieldCase>,
    domains: Vec<DomainCase>,
    mv: Vec<MvCase>,
    snapshots: Vec<SnapshotCase>,
    snapshot_identities: Vec<SnapshotIdentityCase>,
}

#[derive(Deserialize)]
struct SnapshotIdentityCase {
    before: String,
    after: String,
    valid: bool,
}

#[derive(Deserialize)]
struct FieldCase {
    existing: u8,
    incoming: u8,
    valid: bool,
    conflict: bool,
}

#[derive(Deserialize)]
struct DomainCase {
    mask: u8,
    valid: bool,
}

#[derive(Deserialize)]
struct MvCase {
    source_rows: u64,
    view_rows: u64,
    missing_rows: u64,
    extra_rows: u64,
    drifted_rows: u64,
    valid: bool,
}

#[derive(Debug, Deserialize)]
struct SnapshotCase {
    initial: SnapshotCaseState,
    codes: Vec<u8>,
    #[serde(rename = "final")]
    final_state: Option<SnapshotCaseState>,
}

#[derive(Debug, Deserialize)]
struct SnapshotCaseState {
    source: u8,
    mv: u8,
    locked: bool,
    active: Option<u8>,
}

fn component(mask: u8, bit: u8) -> &'static str {
    if mask & (1 << bit) == 0 {
        "0"
    } else {
        "1"
    }
}

fn binding(
    mask: u8,
) -> FieldBinding<&'static str, &'static str, &'static str, &'static str, &'static str> {
    FieldBinding {
        namespace: component(mask, 0),
        credential: component(mask, 1),
        coordinates: component(mask, 2),
        fact_source: component(mask, 3),
        fact_digest: component(mask, 4),
    }
}

fn snapshot_state(state: &SnapshotCaseState) -> SnapshotState<u8> {
    SnapshotState {
        source: state.source,
        mv: state.mv,
        locked: state.locked,
        active: state.active,
    }
}

fn snapshot_step(code: u8) -> SnapshotStep<u8> {
    match code {
        0 => SnapshotStep::Write(0),
        1 => SnapshotStep::Write(1),
        2 => SnapshotStep::Acquire,
        3 => SnapshotStep::Publish,
        other => panic!("unexpected snapshot event code {other}"),
    }
}

#[test]
fn lean_generated_vectors_match_rust_public_certificates() {
    let vectors: Conformance = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../Formal/runtime-conformance.json"
    )))
    .expect("valid Lean conformance JSON");

    assert_eq!(vectors.field.len(), 1024);
    for existing in 0..32_u8 {
        for incoming in 0..32_u8 {
            let case = &vectors.field[usize::from(existing) * 32 + usize::from(incoming)];
            assert_eq!((case.existing, case.incoming), (existing, incoming));
            let certificate = FieldBindingCertificate::new(&binding(existing), &binding(incoming));
            assert_eq!(
                certificate.valid(),
                case.valid,
                "valid {existing}/{incoming}"
            );
            assert_eq!(
                certificate.conflict(),
                case.conflict,
                "conflict {existing}/{incoming}"
            );
        }
    }

    assert_eq!(vectors.domains.len(), 32);
    for mask in 0..32_u8 {
        let case = &vectors.domains[usize::from(mask)];
        assert_eq!(case.mask, mask);
        let covered = ExchangeDomain::ALL
            .iter()
            .enumerate()
            .filter(|(bit, _)| mask & (1 << bit) != 0)
            .map(|(_, domain)| *domain)
            .collect();
        assert_eq!(
            DomainCoverageCertificate {
                covered,
                indeterminate: false
            }
            .is_valid(),
            case.valid,
            "domain mask {mask}"
        );
    }

    assert_eq!(vectors.mv.len(), 4);
    let expected_mv = [
        (0, 0, 0, 0, 0, true),
        (2, 1, 1, 0, 0, false),
        (1, 2, 0, 1, 0, false),
        (1, 1, 0, 0, 1, false),
    ];
    for (case, expected) in vectors.mv.into_iter().zip(expected_mv) {
        let inputs = (
            case.source_rows,
            case.view_rows,
            case.missing_rows,
            case.extra_rows,
            case.drifted_rows,
        );
        assert_eq!(
            inputs,
            (expected.0, expected.1, expected.2, expected.3, expected.4)
        );
        assert_eq!(
            MvRefreshCertificate::new(
                case.source_rows,
                case.view_rows,
                case.missing_rows,
                case.extra_rows,
                case.drifted_rows,
            )
            .is_valid(),
            case.valid
        );
        assert_eq!(case.valid, expected.5);
    }

    assert_eq!(vectors.snapshot_identities.len(), 16);
    for (index, case) in vectors.snapshot_identities.iter().enumerate() {
        let expected_before = ["", "snapshot-a", "snapshot-b", "snapshot-c"][index / 4];
        let expected_after = ["", "snapshot-a", "snapshot-b", "snapshot-c"][index % 4];
        assert_eq!(
            (case.before.as_str(), case.after.as_str()),
            (expected_before, expected_after)
        );
        assert_eq!(
            SnapshotIdentityCertificate::new(case.before.clone(), case.after.clone()).is_valid(),
            case.valid,
            "snapshot identity {expected_before}/{expected_after}"
        );
    }

    assert_eq!(vectors.snapshots.len(), 2040);
    for (index, case) in vectors.snapshots.iter().enumerate() {
        let steps: Vec<SnapshotStep<u8>> = case.codes.iter().copied().map(snapshot_step).collect();
        let actual = snapshot_state(&case.initial).run(&steps);
        let expected = case.final_state.as_ref().map(snapshot_state);
        assert_eq!(
            actual, expected,
            "snapshot case {index} initial={:?} codes={:?}",
            case.initial, case.codes
        );
    }
}

#[test]
fn snapshot_execution_certificate_rejects_tampered_final() {
    let mut certificate = SnapshotExecutionCertificate::new(
        SnapshotState::unlocked(0_u8, 0_u8),
        vec![SnapshotStep::Acquire, SnapshotStep::Publish],
        SnapshotState::unlocked(0_u8, 0_u8),
    );
    assert!(certificate.is_valid());
    certificate.r#final.mv = 1;
    assert!(!certificate.is_valid());
}
