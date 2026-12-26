//! Explicit-policy exact unit conversion and independent quantization coverage:
//! BigInt mantissa/scale rationals, checked Decimal overflow/rounding rejection,
//! ordered unit direction binding, and scale/rounding metadata.

use runtime_contract::refinement::{
    quantize_unit_value, try_exact_unit_conversion, QuantizedValue, RoundingMode,
    UnitConversionCertificate, UnitConversionInput, UnitConversionPolicy,
};
use rust_decimal::Decimal;

fn d(value: &str) -> Decimal {
    value.parse().expect("decimal literal")
}

/// Test-only policy label: not an authoritative rate source.
fn policy_with_units(
    rate_num: Decimal,
    rate_den: Decimal,
    source_unit: &str,
    target_unit: &str,
) -> UnitConversionPolicy {
    UnitConversionPolicy {
        source_dimension: "mass".to_string(),
        target_dimension: "mass".to_string(),
        source_unit: source_unit.to_string(),
        target_unit: target_unit.to_string(),
        rate_num,
        rate_den,
        authority: "test-authority".to_string(),
        provenance: "test-provenance".to_string(),
        version: "test-v1".to_string(),
        effective_from: 100,
        effective_until: 200,
    }
}

fn policy(rate_num: Decimal, rate_den: Decimal) -> UnitConversionPolicy {
    policy_with_units(rate_num, rate_den, "kg-test", "g-test")
}

fn input_with_units(value: Decimal, source_unit: &str, target_unit: &str) -> UnitConversionInput {
    UnitConversionInput {
        dimension: "mass".to_string(),
        source_unit: source_unit.to_string(),
        target_unit: target_unit.to_string(),
        value,
        at_time: 150,
    }
}

fn input(value: Decimal) -> UnitConversionInput {
    input_with_units(value, "kg-test", "g-test")
}

fn certificate(
    rate_num: Decimal,
    rate_den: Decimal,
    value: Decimal,
    target_value: Decimal,
) -> UnitConversionCertificate {
    UnitConversionCertificate {
        policy: policy(rate_num, rate_den),
        input: input(value),
        source_unit: "kg-test".to_string(),
        target_unit: "g-test".to_string(),
        target_value,
    }
}

#[test]
fn exact_kilogram_gram_like_test_policy_is_accepted() {
    // Test-only labels: 1000/1 is an explicit caller policy, not an authoritative rate source.
    let valid = certificate(d("1000"), d("1"), d("2.5"), d("2500"));
    assert!(valid.is_valid());
    assert_eq!(valid.try_target(), Some(d("2500")));
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1000"), d("1")), &input(d("2.5"))),
        Some(d("2500"))
    );
    let rebuilt = UnitConversionCertificate::recompute(policy(d("1000"), d("1")), input(d("2.5")))
        .expect("exact conversion");
    assert_eq!(rebuilt.target_value, d("2500"));
    assert_eq!(rebuilt.source_unit, "kg-test");
    assert_eq!(rebuilt.target_unit, "g-test");
    assert!(rebuilt.is_valid());

    // Decimal numeric equality ignores trailing-scale representation.
    assert!(certificate(d("1000"), d("1"), d("2.5"), d("2500.00")).is_valid());
    assert!(!certificate(d("1000"), d("1"), d("2.5"), d("2499.999")).is_valid());
    assert_eq!(
        certificate(d("1000"), d("1"), d("2.5"), d("2500")).try_target(),
        Some(d("2500"))
    );
}

#[test]
fn one_third_is_rejected_only_for_inexact_decimal_representation() {
    let rounded = d("0.3333333333333333333333333333");
    let rounded_certificate = certificate(d("1"), d("3"), d("1"), rounded);
    assert!(!rounded_certificate.is_valid());
    assert_eq!(rounded_certificate.try_target(), None);
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1"), d("3")), &input(d("1"))),
        None
    );
    assert!(UnitConversionCertificate::recompute(policy(d("1"), d("3")), input(d("1"))).is_none());

    // Exact divisibility under the same 1/3 rate is accepted.
    assert!(certificate(d("1"), d("3"), d("3"), d("1")).is_valid());
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1"), d("3")), &input(d("3"))),
        Some(d("1"))
    );
}

#[test]
fn fractional_decimal_denominators_are_exact_rationals_not_checked_mul_roundtrips() {
    // Critical regression: 1 / 0.3 = 10/3 is not a finite Decimal and must not
    // return a rounded candidate merely because 0.3 * candidate rounds to 1.
    let one_over_point_three = policy(d("1"), d("0.3"));
    assert!(one_over_point_three.is_well_formed());
    assert_eq!(
        try_exact_unit_conversion(&one_over_point_three, &input(d("1"))),
        None
    );
    let rounded_ten_thirds = certificate(
        d("1"),
        d("0.3"),
        d("1"),
        d("3.3333333333333333333333333333"),
    );
    assert!(!rounded_ten_thirds.is_valid());
    assert_eq!(rounded_ten_thirds.try_target(), None);
    assert!(
        UnitConversionCertificate::recompute(policy(d("1"), d("0.3")), input(d("1"))).is_none()
    );

    // Exact cancellations with fractional denominators remain accepted.
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1"), d("0.3")), &input(d("0.3"))),
        Some(d("1"))
    );
    assert!(certificate(d("1"), d("0.3"), d("0.3"), d("1")).is_valid());

    // 0.1 / 0.3 = 1/3: inexact for input 1, exact 1 for input 3.
    assert_eq!(
        try_exact_unit_conversion(&policy(d("0.1"), d("0.3")), &input(d("1"))),
        None
    );
    assert_eq!(
        try_exact_unit_conversion(&policy(d("0.1"), d("0.3")), &input(d("3"))),
        Some(d("1"))
    );
    assert!(certificate(d("0.1"), d("0.3"), d("3"), d("1")).is_valid());
    assert_eq!(
        try_exact_unit_conversion(&policy(d("0.3"), d("0.1")), &input(d("1"))),
        Some(d("3"))
    );

    // Scale-28 fractional rates are also exact rationals; inexact ones fail closed.
    let one_e_minus_28 = Decimal::new(1, 28);
    let three_e_minus_28 = Decimal::new(3, 28);
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1"), d("3")), &input(one_e_minus_28)),
        None
    );
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1"), d("3")), &input(three_e_minus_28)),
        Some(one_e_minus_28)
    );
    assert_eq!(
        try_exact_unit_conversion(
            &policy(Decimal::new(1, 28), Decimal::new(3, 28)),
            &input(d("1"))
        ),
        None
    );
    assert_eq!(
        try_exact_unit_conversion(
            &policy(Decimal::new(1, 28), Decimal::new(3, 28)),
            &input(d("3"))
        ),
        Some(d("1"))
    );
    assert_eq!(
        try_exact_unit_conversion(
            &policy(Decimal::new(1, 28), Decimal::new(2, 28)),
            &input(d("1"))
        ),
        Some(d("0.5"))
    );
}

#[test]
fn zero_and_negative_rates_are_rejected() {
    for (num, den, target) in [
        ("0", "1", "0"),
        ("1", "0", "0"),
        ("-1000", "1", "-25000"),
        ("1000", "-1", "-25000"),
    ] {
        let p = policy(d(num), d(den));
        assert!(!p.is_well_formed(), "rate {num}/{den}");
        let c = certificate(d(num), d(den), d("25"), d(target));
        assert!(!c.is_valid(), "rate {num}/{den}");
        assert_eq!(c.try_target(), None, "rate {num}/{den}");
        assert_eq!(
            try_exact_unit_conversion(&p, &input(d("25"))),
            None,
            "rate {num}/{den}"
        );
        assert!(
            UnitConversionCertificate::recompute(p, input(d("25"))).is_none(),
            "rate {num}/{den}"
        );
    }
}

#[test]
fn dimension_time_authority_and_unit_direction_mismatches_are_rejected() {
    let base = certificate(d("1000"), d("1"), d("25"), d("25000"));
    assert!(base.is_valid());

    for wrong_dimension in ["volume", "massmass", ""] {
        let wrong_input_dimension = UnitConversionCertificate {
            input: UnitConversionInput {
                dimension: wrong_dimension.to_string(),
                ..base.input.clone()
            },
            ..base.clone()
        };
        assert!(
            !wrong_input_dimension.is_valid(),
            "dimension {wrong_dimension}"
        );
        assert_eq!(wrong_input_dimension.try_target(), None);
    }

    let cross_dimension_policy = UnitConversionCertificate {
        policy: UnitConversionPolicy {
            target_dimension: "volume".to_string(),
            ..base.policy.clone()
        },
        ..base.clone()
    };
    assert!(!cross_dimension_policy.is_valid());
    assert_eq!(cross_dimension_policy.try_target(), None);

    for (source, target) in [("", "g-test"), ("kg-test", ""), ("", "")] {
        let p = UnitConversionPolicy {
            source_unit: source.to_string(),
            target_unit: target.to_string(),
            ..base.policy.clone()
        };
        assert!(!p.is_well_formed());
    }

    // Ordered unit pair binds direction on input; swapped or concatenated units reject.
    for (source, target) in [
        ("g-test", "kg-test"),
        ("kg-test", "kg-test"),
        ("kg-testg-test", "g-test"),
        ("", "g-test"),
    ] {
        let wrong_units = UnitConversionCertificate {
            input: input_with_units(d("25"), source, target),
            ..base.clone()
        };
        assert!(!wrong_units.is_valid(), "input units {source}->{target}");
        assert_eq!(wrong_units.try_target(), None);
    }

    // Output unit pair must also match the bound direction.
    for (source, target) in [
        ("g-test", "kg-test"),
        ("g-test", "g-test"),
        ("kg-test", "kg-test"),
        ("", "g-test"),
    ] {
        let wrong_output = UnitConversionCertificate {
            source_unit: source.to_string(),
            target_unit: target.to_string(),
            ..base.clone()
        };
        assert!(!wrong_output.is_valid(), "output units {source}->{target}");
    }

    for at_time in [0, 99, 200, u64::MAX] {
        let c = UnitConversionCertificate {
            input: UnitConversionInput {
                at_time,
                ..base.input.clone()
            },
            ..base.clone()
        };
        assert!(!c.is_valid(), "at_time {at_time}");
        assert_eq!(c.try_target(), None, "at_time {at_time}");
    }
    for at_time in [100, 150, 199] {
        let c = UnitConversionCertificate {
            input: UnitConversionInput {
                at_time,
                ..base.input.clone()
            },
            ..base.clone()
        };
        assert!(c.is_valid(), "at_time {at_time}");
    }

    let empty_window = UnitConversionPolicy {
        effective_from: 150,
        effective_until: 150,
        ..base.policy.clone()
    };
    assert!(!empty_window.is_well_formed());
    let reversed_window = UnitConversionPolicy {
        effective_from: 200,
        effective_until: 100,
        ..base.policy.clone()
    };
    assert!(!reversed_window.is_well_formed());

    let empty_authority = UnitConversionCertificate {
        policy: UnitConversionPolicy {
            authority: String::new(),
            ..base.policy.clone()
        },
        ..base.clone()
    };
    assert!(!empty_authority.is_valid());
    assert!(!empty_authority.is_valid_for_authority(""));

    assert!(base.is_valid_for_authority("test-authority"));
    assert!(!base.is_valid_for_authority("other-authority"));
    assert!(!base.is_valid_for_authority(""));
}

#[test]
fn empty_provenance_and_empty_version_are_rejected() {
    let base = policy(d("1000"), d("1"));
    let empty_provenance = UnitConversionPolicy {
        provenance: String::new(),
        ..base.clone()
    };
    assert!(!empty_provenance.is_well_formed());
    let c = UnitConversionCertificate {
        policy: empty_provenance.clone(),
        input: input(d("25")),
        source_unit: "kg-test".to_string(),
        target_unit: "g-test".to_string(),
        target_value: d("25000"),
    };
    assert!(!c.is_valid());
    assert_eq!(c.try_target(), None);
    assert_eq!(
        try_exact_unit_conversion(&empty_provenance, &input(d("25"))),
        None
    );
    assert!(UnitConversionCertificate::recompute(empty_provenance, input(d("25"))).is_none());

    let empty_version = UnitConversionPolicy {
        version: String::new(),
        ..base
    };
    assert!(!empty_version.is_well_formed());
}

#[test]
fn no_implicit_inverse_or_repeated_conversion_is_accepted() {
    let forward = policy(d("1000"), d("1"));
    // A reversed target under the same policy is not an implicit inverse.
    assert!(!certificate(d("1000"), d("1"), d("2.5"), d("0.0025")).is_valid());
    // Reusing the converted value as a source under the same policy performs a
    // second explicit conversion, not an implicit round trip back to the source.
    assert!(!certificate(d("1000"), d("1"), d("2500"), d("2.5")).is_valid());
    assert_eq!(
        try_exact_unit_conversion(&forward, &input(d("2500"))),
        Some(d("2500000"))
    );
    // The reverse direction requires its own explicit ordered unit pair and rate.
    let reverse = policy_with_units(d("1"), d("1000"), "g-test", "kg-test");
    let reverse_certificate = UnitConversionCertificate {
        policy: reverse.clone(),
        input: input_with_units(d("2500"), "g-test", "kg-test"),
        source_unit: "g-test".to_string(),
        target_unit: "kg-test".to_string(),
        target_value: d("2.5"),
    };
    assert!(reverse_certificate.is_valid());
    assert_eq!(
        try_exact_unit_conversion(&reverse, &input_with_units(d("2500"), "g-test", "kg-test")),
        Some(d("2.5"))
    );
    // Reusing the forward policy with reversed input/output units is rejected.
    let wrong_direction = UnitConversionCertificate {
        policy: forward,
        input: input_with_units(d("2500"), "g-test", "kg-test"),
        source_unit: "g-test".to_string(),
        target_unit: "kg-test".to_string(),
        target_value: d("2.5"),
    };
    assert!(!wrong_direction.is_valid());
}

#[test]
fn scale_28_exact_conversion_is_accepted_and_inexact_division_rejected() {
    let one_unit = Decimal::new(1, 28);
    let two_units = Decimal::new(2, 28);
    let three_units = Decimal::new(3, 28);

    assert!(certificate(d("1"), d("1"), one_unit, one_unit).is_valid());
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1"), d("1")), &input(one_unit)),
        Some(one_unit)
    );
    assert_eq!(
        try_exact_unit_conversion(&policy(d("2"), d("1")), &input(one_unit)),
        Some(two_units)
    );

    // Under an explicit 1/3 policy, 3e-28 divides exactly into 1e-28.
    assert!(certificate(d("1"), d("3"), three_units, one_unit).is_valid());
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1"), d("3")), &input(three_units)),
        Some(one_unit)
    );

    // 1e-28 / 2 = 5e-29 is not representable at scale 28; fail closed.
    let half = certificate(d("1"), d("2"), one_unit, d("0"));
    assert!(!half.is_valid());
    assert_eq!(half.try_target(), None);
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1"), d("2")), &input(one_unit)),
        None
    );
}

#[test]
fn decimal_max_min_boundaries_are_exact_and_fail_closed_when_unrepresentable() {
    assert!(certificate(d("1"), d("1"), Decimal::MAX, Decimal::MAX).is_valid());
    assert!(certificate(d("1"), d("1"), Decimal::MIN, Decimal::MIN).is_valid());
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1"), d("1")), &input(Decimal::MAX)),
        Some(Decimal::MAX)
    );
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1"), d("1")), &input(Decimal::MIN)),
        Some(Decimal::MIN)
    );

    // Exact rational cancellation beyond Decimal intermediate range remains exact.
    assert!(certificate(Decimal::MAX, Decimal::MAX, d("5"), d("5")).is_valid());
    assert_eq!(
        try_exact_unit_conversion(&policy(Decimal::MAX, Decimal::MAX), &input(d("5"))),
        Some(d("5"))
    );
    assert!(certificate(Decimal::MAX, Decimal::MAX, Decimal::MAX, Decimal::MAX).is_valid());

    // MAX/MIN * 2 is beyond Decimal range; fail closed.
    let max_overflow = certificate(d("2"), d("1"), Decimal::MAX, Decimal::MAX);
    assert!(!max_overflow.is_valid());
    assert_eq!(max_overflow.try_target(), None);
    let min_overflow = certificate(d("2"), d("1"), Decimal::MIN, Decimal::MIN);
    assert!(!min_overflow.is_valid());
    assert_eq!(min_overflow.try_target(), None);

    // Exact cross-check still works at tiny rates; claimed MAX target is false.
    let tiny_rate = certificate(d("1"), Decimal::MAX, Decimal::MAX, Decimal::MAX);
    assert!(!tiny_rate.is_valid());
    assert_eq!(tiny_rate.try_target(), Some(d("1")));
    let exact_tiny_rate = certificate(d("1"), Decimal::MAX, Decimal::MAX, d("1"));
    assert!(exact_tiny_rate.is_valid());
    assert_eq!(exact_tiny_rate.try_target(), Some(d("1")));

    // MAX / 2 is not exactly representable as Decimal; fail closed.
    let half_max = certificate(d("1"), d("2"), Decimal::MAX, d("0"));
    assert!(!half_max.is_valid());
    assert_eq!(half_max.try_target(), None);
    assert_eq!(
        try_exact_unit_conversion(&policy(d("1"), d("2")), &input(Decimal::MAX)),
        None
    );
}

#[test]
fn quantize_half_even_and_toward_zero_with_scale_metadata() {
    let cases = [
        ("2.5", 0, RoundingMode::HalfEven, "2"),
        ("3.5", 0, RoundingMode::HalfEven, "4"),
        ("-2.5", 0, RoundingMode::HalfEven, "-2"),
        ("-3.5", 0, RoundingMode::HalfEven, "-4"),
        ("0.125", 2, RoundingMode::HalfEven, "0.12"),
        ("0.135", 2, RoundingMode::HalfEven, "0.14"),
        ("1.2345", 3, RoundingMode::HalfEven, "1.234"),
        ("1.2355", 3, RoundingMode::HalfEven, "1.236"),
        ("1.99", 0, RoundingMode::TowardZero, "1"),
        ("-1.99", 0, RoundingMode::TowardZero, "-1"),
        ("2.5", 0, RoundingMode::TowardZero, "2"),
        ("-2.5", 0, RoundingMode::TowardZero, "-2"),
        ("1.239", 2, RoundingMode::TowardZero, "1.23"),
    ];
    for (raw, scale, mode, expected) in cases {
        let quantized = quantize_unit_value(d(raw), scale, mode)
            .unwrap_or_else(|| panic!("quantize {raw} scale {scale} {mode:?}"));
        assert_eq!(quantized.value, d(expected), "{raw} -> {expected}");
        assert_eq!(quantized.scale, scale);
        assert_eq!(quantized.rounding, mode);
        assert!(quantized.scale_metadata_matches());
        assert_eq!(quantized.value.scale(), scale);
    }

    // Increasing scale pads metadata scale while preserving numeric value.
    let padded = quantize_unit_value(d("1.5"), 2, RoundingMode::HalfEven).expect("pads");
    assert_eq!(padded.value, d("1.5"));
    assert_eq!(padded.scale, 2);
    assert_eq!(padded.value.scale(), 2);
    assert!(padded.scale_metadata_matches());
}

#[test]
fn quantize_is_idempotent_and_meets_explicit_error_bounds() {
    let cases = [
        ("0.125", 2, RoundingMode::HalfEven, "0.12", "0.005"),
        ("1.2345", 3, RoundingMode::HalfEven, "1.234", "0.0005"),
        ("1.2355", 3, RoundingMode::HalfEven, "1.236", "0.0005"),
        ("-1.2345", 3, RoundingMode::HalfEven, "-1.234", "0.0005"),
        ("1.239", 2, RoundingMode::TowardZero, "1.23", "0.01"),
        ("-1.239", 2, RoundingMode::TowardZero, "-1.23", "0.01"),
    ];
    for (raw, scale, mode, expected, bound) in cases {
        let first = quantize_unit_value(d(raw), scale, mode).expect("first quantize");
        assert_eq!(first.value, d(expected));
        let second = quantize_unit_value(first.value, scale, mode).expect("requantize");
        assert_eq!(second, first, "idempotence {raw} scale {scale} {mode:?}");
        assert!(second.scale_metadata_matches());
        let error = (first.value - d(raw)).abs();
        match mode {
            RoundingMode::HalfEven => assert!(
                error <= d(bound),
                "error {error} exceeds {bound} for {raw} scale {scale} {mode:?}"
            ),
            RoundingMode::TowardZero => assert!(
                error < d(bound),
                "error {error} is not strictly below {bound} for {raw} scale {scale} {mode:?}"
            ),
        }
    }
}

#[test]
fn quantize_rejects_out_of_range_scale_and_decimal_overflow() {
    assert!(quantize_unit_value(d("1"), 29, RoundingMode::HalfEven).is_none());
    assert!(quantize_unit_value(d("1"), 29, RoundingMode::TowardZero).is_none());
    assert_eq!(
        quantize_unit_value(Decimal::MAX, 0, RoundingMode::HalfEven),
        Some(QuantizedValue {
            value: Decimal::MAX,
            scale: 0,
            rounding: RoundingMode::HalfEven,
        })
    );
    assert_eq!(
        quantize_unit_value(Decimal::MIN, 0, RoundingMode::TowardZero)
            .expect("MIN at scale 0")
            .value,
        Decimal::MIN
    );
    // Scaling a 96-bit mantissa up to a finer scale can overflow the Decimal range.
    assert!(quantize_unit_value(Decimal::MAX, 1, RoundingMode::HalfEven).is_none());
    assert!(quantize_unit_value(Decimal::MAX, 28, RoundingMode::HalfEven).is_none());
    assert!(quantize_unit_value(d("8"), 28, RoundingMode::HalfEven).is_none());
    let padded =
        quantize_unit_value(d("1.5"), 28, RoundingMode::HalfEven).expect("1.5 fits at scale 28");
    assert_eq!(padded.scale, 28);
    assert_eq!(padded.value.scale(), 28);
    assert!(padded.scale_metadata_matches());
    assert_eq!(padded.value, d("1.5"));
}
