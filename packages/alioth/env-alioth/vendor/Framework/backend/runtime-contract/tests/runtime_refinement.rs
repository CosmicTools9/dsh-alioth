//! 公共运行时精化证书消费测试：只经 `runtime_contract` 公共 API 验收。

use runtime_contract::refinement::{
    try_materialize_reference, try_recompute_reference, BalanceTransition,
    DomainCoverageCertificate, ExchangeDomain, MaterializationCertificate, TransferCertificate,
};
use rust_decimal::Decimal;

fn d(value: i64) -> Decimal {
    Decimal::from(value)
}

#[test]
fn balance_certificate_validates_persisted_transition_equation() {
    let valid = BalanceTransition::try_from_after(d(9), d(5), d(3)).expect("不溢出");
    assert_eq!(valid.before, d(7));
    assert!(valid.is_valid());

    let invalid = BalanceTransition {
        before: d(6),
        income: d(5),
        outgo: d(3),
        after: d(9),
    };
    assert!(!invalid.is_valid());
    assert!(BalanceTransition::try_from_after_f64(f64::NAN, 1.0, 0.0).is_err());
    assert!(BalanceTransition::try_from_after_f64(1.0, f64::INFINITY, 0.0).is_err());
}

#[test]
fn transfer_certificate_requires_equal_valued_balanced_legs() {
    let valid = TransferCertificate {
        source_before: d(10),
        source_after: d(5),
        dest_before: d(2),
        dest_after: d(7),
        income: d(5),
        outgo: d(5),
    };
    assert!(valid.is_valid());
    assert_eq!(valid.source_after + valid.dest_after, d(12));

    let unequal = TransferCertificate {
        income: d(4),
        dest_after: d(6),
        ..valid
    };
    assert!(!unequal.is_valid());
}

#[test]
fn theory_domain_coverage_is_complete_only_with_all_five_and_no_indeterminacy() {
    assert_eq!(
        ExchangeDomain::ALL.map(ExchangeDomain::code),
        ["L", "C", "G", "P", "F"]
    );
    assert!(DomainCoverageCertificate {
        covered: ExchangeDomain::ALL.to_vec(),
        indeterminate: false,
    }
    .is_valid());
    assert!(!DomainCoverageCertificate {
        covered: vec![ExchangeDomain::L, ExchangeDomain::C],
        indeterminate: false,
    }
    .is_valid());
    assert!(!DomainCoverageCertificate {
        covered: ExchangeDomain::ALL.to_vec(),
        indeterminate: true,
    }
    .is_valid());
}

#[test]
fn materialization_reference_matches_incremental_fold_and_detects_drift() {
    let deltas = [d(5), d(-2), d(7), d(-3)];
    let incremental = try_materialize_reference(d(11), &deltas).expect("不溢出");
    let recomputed = d(11) + try_recompute_reference(&deltas).expect("不溢出");
    assert_eq!(incremental, d(18));
    assert_eq!(incremental, recomputed);
    assert!(MaterializationCertificate {
        incremental,
        fully_recomputed: recomputed,
    }
    .is_valid());
    assert!(!MaterializationCertificate {
        incremental,
        fully_recomputed: recomputed + d(1),
    }
    .is_valid());
}
