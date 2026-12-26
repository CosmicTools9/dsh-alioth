//! Checked Decimal arithmetic for proof-carrying runtime refinement certificates.

use runtime_contract::refinement::{
    try_materialize_reference, try_recompute_reference, BalanceTransition,
    MaterializationCertificate, MeasureTransition, MultiMeasureCertificate, RollupCertificate,
    StocktakeCalibrationCertificate, StocktakeCertificate, TransferCertificate,
};
use rust_decimal::Decimal;

fn d(value: &str) -> Decimal {
    value.parse().expect("decimal literal")
}

fn transition(before: Decimal, delta: Decimal, after: Decimal) -> MeasureTransition {
    MeasureTransition::new(before, delta, after)
}

#[test]
fn measure_transition_checked_add_covers_bounds_precision_scale_and_negatives() {
    // 0.1 + 0.2 is exact in decimal; scale-28 drift is rejected.
    let classical = transition(d("0.1"), d("0.2"), d("0.3"));
    assert!(classical.is_valid());
    assert_eq!(classical.try_after(), Some(d("0.3")));
    let drifted = transition(d("0.1"), d("0.2"), d("0.3000000000000000000000000001"));
    assert!(!drifted.is_valid());

    let unit = Decimal::new(1, 28);
    let two_units = Decimal::new(2, 28);
    let fine = transition(unit, unit, two_units);
    assert!(fine.is_valid());
    assert_eq!(fine.try_after(), Some(two_units));

    let negative = transition(d("-5.5"), d("-2.25"), d("-7.75"));
    assert!(negative.is_valid());
    assert!(!transition(d("-5.5"), d("-2.25"), d("-7.7")).is_valid());

    assert!(transition(Decimal::MAX, Decimal::ZERO, Decimal::MAX).is_valid());
    let max_plus_one = transition(Decimal::MAX, d("1"), Decimal::MAX);
    assert!(!max_plus_one.is_valid());
    assert_eq!(max_plus_one.try_after(), None);
    let min_minus_one = transition(Decimal::MIN, d("-1"), Decimal::MIN);
    assert!(!min_minus_one.is_valid());
    assert_eq!(min_minus_one.try_after(), None);

    let cancel = transition(Decimal::MAX, Decimal::MIN, Decimal::ZERO);
    assert!(cancel.is_valid());

    // Scale 28 alignment stays exact for a representable mixed-scale sum.
    let mixed = transition(d("0.1"), unit, d("0.1000000000000000000000000001"));
    assert!(mixed.is_valid());
    assert_eq!(mixed.try_after(), Some(d("0.1000000000000000000000000001")));
    assert!(!transition(d("0.1"), unit, d("0.1000000000000000000000000002")).is_valid());
}

#[test]
fn multi_measure_certificate_requires_every_checked_measure() {
    let valid = MultiMeasureCertificate {
        qty: transition(d("0.1"), d("0.2"), d("0.3")),
        weight: transition(d("4"), d("-1.5"), d("2.5")),
        volume: transition(d("-8"), d("0"), d("-8")),
        amount: transition(Decimal::MAX, Decimal::MIN, Decimal::ZERO),
    };
    assert!(valid.is_valid());
    for invalid in [
        MultiMeasureCertificate {
            qty: transition(Decimal::MAX, d("1"), Decimal::MAX),
            ..valid
        },
        MultiMeasureCertificate {
            weight: transition(Decimal::MIN, d("-1"), Decimal::MIN),
            ..valid
        },
        MultiMeasureCertificate {
            amount: transition(d("10.10"), d("2.20"), d("12.31")),
            ..valid
        },
    ] {
        assert!(!invalid.is_valid());
    }
}

#[test]
fn balance_transition_checked_arithmetic_and_try_from_after() {
    let valid = BalanceTransition::try_from_after(d("9"), d("5"), d("3"));
    assert_eq!(
        valid,
        Some(BalanceTransition {
            before: d("7"),
            income: d("5"),
            outgo: d("3"),
            after: d("9"),
        })
    );
    assert!(valid.expect("not overflowed").is_valid());

    let negative = BalanceTransition::try_from_after(d("-12"), d("-5"), d("-3")).expect("不溢出");
    assert_eq!(negative.before, d("-10"));
    assert!(negative.is_valid());

    assert!(!BalanceTransition {
        before: Decimal::MAX,
        income: d("1"),
        outgo: Decimal::ZERO,
        after: Decimal::MAX,
    }
    .is_valid());
    assert!(!BalanceTransition {
        before: Decimal::MIN,
        income: Decimal::ZERO,
        outgo: d("1"),
        after: Decimal::MIN,
    }
    .is_valid());
    assert!(BalanceTransition {
        before: Decimal::MAX,
        income: Decimal::ZERO,
        outgo: Decimal::MAX,
        after: Decimal::ZERO,
    }
    .is_valid());
    let scale_precise = BalanceTransition {
        before: Decimal::new(1, 28),
        income: Decimal::new(2, 28),
        outgo: Decimal::new(1, 28),
        after: Decimal::new(2, 28),
    };
    assert!(scale_precise.is_valid());

    assert_eq!(
        BalanceTransition::try_from_after(Decimal::MIN, d("1"), Decimal::ZERO),
        None
    );
    assert_eq!(
        BalanceTransition::try_from_after(Decimal::MAX, Decimal::ZERO, d("1")),
        None
    );

    let precise = BalanceTransition::try_from_after(d("0.3"), d("0.2"), d("0.1")).expect("不溢出");
    assert_eq!(precise.before, d("0.2"));
    assert!(precise.is_valid());

    assert!(BalanceTransition::try_from_after_f64(f64::NAN, 1.0, 0.0).is_err());
    assert!(BalanceTransition::try_from_after_f64(1.0, f64::INFINITY, 0.0).is_err());
}

#[test]
fn transfer_certificate_checked_legs_fail_closed_on_overflow() {
    let valid = TransferCertificate {
        source_before: d("10"),
        source_after: d("5"),
        dest_before: d("2"),
        dest_after: d("7"),
        income: d("5"),
        outgo: d("5"),
    };
    assert!(valid.is_valid());
    assert!(!TransferCertificate {
        income: d("4"),
        dest_after: d("6"),
        ..valid
    }
    .is_valid());

    let source_underflow = TransferCertificate {
        source_before: Decimal::MIN,
        source_after: Decimal::MIN,
        dest_before: Decimal::ZERO,
        dest_after: d("1"),
        income: d("1"),
        outgo: d("1"),
    };
    assert!(!source_underflow.is_valid());

    let dest_overflow = TransferCertificate {
        source_before: d("1"),
        source_after: Decimal::ZERO,
        dest_before: Decimal::MAX,
        dest_after: Decimal::MAX,
        income: d("1"),
        outgo: d("1"),
    };
    assert!(!dest_overflow.is_valid());

    let bounds = TransferCertificate {
        source_before: Decimal::MAX,
        source_after: Decimal::MAX,
        dest_before: Decimal::MIN,
        dest_after: Decimal::MIN,
        income: Decimal::ZERO,
        outgo: Decimal::ZERO,
    };
    assert!(bounds.is_valid());

    let negative = TransferCertificate {
        source_before: d("-10"),
        source_after: d("-15"),
        dest_before: d("-2"),
        dest_after: d("3"),
        income: d("5"),
        outgo: d("5"),
    };
    assert!(negative.is_valid());
}

#[test]
fn rollup_checked_running_sum_and_overflow() {
    let valid = RollupCertificate::new(d("12"), d("2"), vec![d("7"), d("3")], true);
    assert!(valid.is_valid());
    assert_eq!(valid.try_fully_recomputed(), Some(d("12")));
    assert!(!RollupCertificate::new(d("11"), d("2"), vec![d("7"), d("3")], true).is_valid());
    assert!(!RollupCertificate::new(d("12"), d("2"), vec![d("7"), d("3")], false).is_valid());

    let negative = RollupCertificate::new(d("-9"), d("-2"), vec![d("-3"), d("-4")], true);
    assert!(negative.is_valid());
    assert_eq!(negative.try_fully_recomputed(), Some(d("-9")));

    let cancel = RollupCertificate::new(Decimal::ZERO, Decimal::MAX, vec![Decimal::MIN], true);
    assert!(cancel.is_valid());

    // The ordered running sum overflows before a later child could cancel it.
    let transient = RollupCertificate::new(Decimal::MAX, Decimal::MAX, vec![d("1"), d("-1")], true);
    assert_eq!(transient.try_fully_recomputed(), None);
    assert!(!transient.is_valid());

    let underflow = RollupCertificate::new(Decimal::MIN, Decimal::MIN, vec![d("-1")], true);
    assert_eq!(underflow.try_fully_recomputed(), None);
    assert!(!underflow.is_valid());

    let unit = Decimal::new(1, 28);
    let scale = RollupCertificate::new(
        Decimal::new(6, 28),
        unit,
        vec![Decimal::new(2, 28), Decimal::new(3, 28)],
        true,
    );
    assert!(scale.is_valid());
    assert_eq!(scale.try_fully_recomputed(), Some(Decimal::new(6, 28)));
}

#[test]
fn stocktake_projection_and_calibration_checked_arithmetic() {
    let gain = StocktakeCertificate::new(d("10"), d("13.5"), Some(d("13.5")), Some(d("3.5")));
    assert!(gain.is_valid());
    assert_eq!(gain.try_calibration_delta(), Some(d("3.5")));
    let loss = StocktakeCertificate::new(d("10"), d("8"), Some(d("8")), Some(d("-2")));
    assert!(loss.is_valid());
    assert_eq!(loss.try_calibration_delta(), Some(d("-2")));
    assert!(!StocktakeCertificate::new(d("10"), d("8"), None, Some(d("-2"))).is_valid());
    assert!(!StocktakeCertificate::new(d("10"), d("8"), Some(d("8")), Some(d("2"))).is_valid());

    let overflow =
        StocktakeCertificate::new(Decimal::MIN, Decimal::MAX, Some(Decimal::MAX), Some(d("0")));
    assert_eq!(overflow.try_calibration_delta(), None);
    assert!(!overflow.is_valid());
    let no_projection =
        StocktakeCertificate::new(Decimal::MIN, Decimal::MAX, Some(Decimal::MAX), None);
    assert!(!no_projection.is_valid());

    let precise = StocktakeCertificate::new(d("0.1"), d("0.3"), Some(d("0.3")), Some(d("0.2")));
    assert!(precise.is_valid());

    let gain_cal = StocktakeCalibrationCertificate::new(d("10"), d("13.5"), d("3.5"), d("13.5"));
    let loss_cal = StocktakeCalibrationCertificate::new(d("13.5"), d("8"), d("-5.5"), d("8"));
    assert!(gain_cal.is_valid());
    assert_eq!(gain_cal.try_expected_delta(), Some(d("3.5")));
    assert_eq!(gain_cal.try_expected_book_after(), Some(d("13.5")));
    assert!(loss_cal.is_valid());
    assert_eq!(loss_cal.try_expected_delta(), Some(d("-5.5")));
    assert!(!StocktakeCalibrationCertificate::new(d("10"), d("8"), d("-2"), d("7")).is_valid());
    assert!(!StocktakeCalibrationCertificate::new(d("10"), d("8"), d("2"), d("8")).is_valid());

    let cal_overflow =
        StocktakeCalibrationCertificate::new(Decimal::MIN, Decimal::MAX, d("0"), Decimal::MAX);
    assert_eq!(cal_overflow.try_expected_delta(), None);
    assert!(!cal_overflow.is_valid());

    let unit = Decimal::new(1, 28);
    let fine = StocktakeCalibrationCertificate::new(
        unit,
        Decimal::new(3, 28),
        Decimal::new(2, 28),
        Decimal::new(3, 28),
    );
    assert!(fine.is_valid());
    assert_eq!(fine.try_expected_delta(), Some(Decimal::new(2, 28)));

    let max_zero = StocktakeCalibrationCertificate::new(
        Decimal::MAX,
        Decimal::MAX,
        Decimal::ZERO,
        Decimal::MAX,
    );
    assert!(max_zero.is_valid());
}

#[test]
fn materialization_reference_checked_fold_covers_overflow_precision_and_negatives() {
    let deltas = [d("5"), d("-2"), d("7"), d("-3")];
    assert_eq!(try_materialize_reference(d("11"), &deltas), Some(d("18")));
    assert_eq!(try_recompute_reference(&deltas), Some(d("7")));
    let incremental = try_materialize_reference(d("11"), &deltas).expect("不溢出");
    let recomputed = d("11") + try_recompute_reference(&deltas).expect("不溢出");
    assert!(MaterializationCertificate {
        incremental,
        fully_recomputed: recomputed,
    }
    .is_valid());
    assert!(!MaterializationCertificate {
        incremental,
        fully_recomputed: recomputed + d("1"),
    }
    .is_valid());

    assert_eq!(
        try_recompute_reference(&[d("0.1"), d("0.2")]),
        Some(d("0.3"))
    );
    let unit = Decimal::new(1, 28);
    assert_eq!(
        try_recompute_reference(&[unit, unit]),
        Some(Decimal::new(2, 28))
    );
    assert_eq!(
        try_materialize_reference(d("-3"), &[d("-4"), d("2")]),
        Some(d("-5"))
    );
    assert_eq!(
        try_recompute_reference(&[Decimal::MAX, Decimal::MIN]),
        Some(Decimal::ZERO)
    );
    assert_eq!(try_recompute_reference(&[Decimal::MAX, d("1")]), None);
    assert_eq!(try_recompute_reference(&[Decimal::MIN, d("-1")]), None);
    assert_eq!(
        try_recompute_reference(&[Decimal::MAX, d("1"), d("-1")]),
        None
    );
    assert_eq!(try_materialize_reference(Decimal::MAX, &[d("1")]), None);
    assert_eq!(try_materialize_reference(Decimal::MIN, &[d("-1")]), None);
    assert_eq!(
        try_materialize_reference(d("0.1"), &[unit]),
        Some(d("0.1000000000000000000000000001"))
    );
}
