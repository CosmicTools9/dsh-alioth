use super::{
    MeasureTransition, MultiMeasureCertificate, MvRefreshCertificate, RollupCertificate,
    StocktakeCalibrationCertificate, StocktakeCertificate,
};
use rust_decimal::Decimal;

fn d(value: &str) -> Decimal {
    value.parse().unwrap()
}

fn transition(before: &str, delta: &str, after: &str) -> MeasureTransition {
    MeasureTransition::new(d(before), d(delta), d(after))
}

#[test]
fn multi_measure_requires_each_independent_decimal_transition() {
    let valid = MultiMeasureCertificate {
        qty: transition("9007199254740993.1", "0.2", "9007199254740993.3"),
        weight: transition("4", "-1.5", "2.5"),
        volume: transition("8", "0", "8"),
        amount: transition("10.10", "2.20", "12.30"),
    };
    assert!(valid.is_valid());
    let invalid = MultiMeasureCertificate {
        amount: transition("10.10", "2.20", "12.31"),
        ..valid
    };
    assert!(!invalid.is_valid());
}

#[test]
fn nested_rollup_requires_direct_plus_all_child_recomputations() {
    let valid = RollupCertificate::new(d("12"), d("2"), vec![d("7"), d("3")], true);
    assert!(valid.is_valid());
    assert_eq!(valid.try_fully_recomputed(), Some(d("12")));
    assert!(!RollupCertificate::new(d("11"), d("2"), vec![d("7"), d("3")], true).is_valid());
    assert!(!RollupCertificate::new(d("12"), d("2"), vec![d("7"), d("3")], false).is_valid());
}

#[test]
fn stocktake_binds_latest_projection_and_signed_calibration_delta() {
    let gain = StocktakeCertificate::new(d("10"), d("13.5"), Some(d("13.5")), Some(d("3.5")));
    assert!(gain.is_valid());
    assert_eq!(gain.try_calibration_delta(), Some(d("3.5")));
    let loss = StocktakeCertificate::new(d("10"), d("8"), Some(d("8")), Some(d("-2")));
    assert!(loss.is_valid());
    assert!(!StocktakeCertificate::new(d("10"), d("8"), None, Some(d("-2"))).is_valid());
    assert!(!StocktakeCertificate::new(d("10"), d("8"), Some(d("8")), Some(d("2"))).is_valid());
}

#[test]
fn stocktake_calibration_converges_book_to_counted() {
    let gain = StocktakeCalibrationCertificate::new(d("10"), d("13.5"), d("3.5"), d("13.5"));
    let loss = StocktakeCalibrationCertificate::new(d("13.5"), d("8"), d("-5.5"), d("8"));
    assert!(gain.is_valid());
    assert!(loss.is_valid());
    assert!(!StocktakeCalibrationCertificate::new(d("10"), d("8"), d("-2"), d("7")).is_valid());
    assert!(!StocktakeCalibrationCertificate::new(d("10"), d("8"), d("2"), d("8")).is_valid());
}

#[test]
fn mv_refresh_rejects_missing_extra_and_drifted_rows() {
    let valid = MvRefreshCertificate::new(3, 3, 0, 0, 0);
    assert!(valid.is_valid());
    for invalid in [
        MvRefreshCertificate::new(3, 2, 0, 0, 0),
        MvRefreshCertificate::new(3, 3, 1, 0, 0),
        MvRefreshCertificate::new(3, 3, 0, 1, 0),
        MvRefreshCertificate::new(3, 3, 0, 0, 1),
    ] {
        assert!(!invalid.is_valid());
    }
}
