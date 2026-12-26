//! Explicit-policy exact unit conversion certificates and an independent
//! quantization layer.
//!
//! Exact conversion is a pure rational check over caller-supplied policies and
//! inputs. It performs no I/O, never looks up authoritative rates, and does not
//! invert policies, chain repeated conversions, concatenate unit strings, or
//! conflate conservation across different dimensions.
//!
//! A policy is valid only when:
//! - `source_dimension` and `target_dimension` are non-empty and equal (same-dimension
//!   conversion only; cross-dimension conversion remains out of scope);
//! - `source_unit` and `target_unit` are non-empty and bind the ordered direction;
//! - `rate_num` and `rate_den` are both strictly positive (`rate_den == 0` is rejected);
//! - `authority`, `provenance`, and `version` are non-empty;
//! - `effective_from < effective_until`, and the input `at_time` falls in the half-open
//!   window `[effective_from, effective_until)`.
//!
//! Exactness compares Decimal mantissa/scale values as exact rationals using
//! `num_bigint::BigInt`; `checked_mul` is never treated as a rounding-free proof.
//! The recomputed target is returned only when the exact rational result is
//! representable as a `Decimal` (scale <= 28 and 96-bit mantissa); otherwise
//! `None`/`false` is returned. The certificate does not prove that the policy's
//! rate is authoritative and does not cover automatic business calibration.
//!
//! Quantization is a separate layer with an explicit target scale and rounding
//! mode (`HalfEven` / `TowardZero`). It uses checked integer arithmetic and
//! reports scale metadata; it is not mixed into exact conversion.

use std::cmp::Ordering;

use num_bigint::{BigInt, Sign};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Caller-supplied explicit conversion policy. Rate fields are signed so that
/// zero and negative rates can be represented and rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitConversionPolicy {
    pub source_dimension: String,
    pub target_dimension: String,
    pub source_unit: String,
    pub target_unit: String,
    pub rate_num: Decimal,
    pub rate_den: Decimal,
    pub authority: String,
    pub provenance: String,
    pub version: String,
    pub effective_from: u64,
    pub effective_until: u64,
}

impl UnitConversionPolicy {
    /// Whether the policy itself is explicit and complete.
    pub fn is_well_formed(&self) -> bool {
        !self.source_dimension.is_empty()
            && !self.target_dimension.is_empty()
            && self.source_dimension == self.target_dimension
            && !self.source_unit.is_empty()
            && !self.target_unit.is_empty()
            && self.rate_num > Decimal::ZERO
            && self.rate_den > Decimal::ZERO
            && !self.authority.is_empty()
            && !self.provenance.is_empty()
            && !self.version.is_empty()
            && self.effective_from < self.effective_until
    }

    /// Half-open effective window `[effective_from, effective_until)`.
    pub fn in_window(&self, at_time: u64) -> bool {
        self.effective_from <= at_time && at_time < self.effective_until
    }
}

/// Input carrying dimension, ordered unit pair, value, and time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitConversionInput {
    pub dimension: String,
    pub source_unit: String,
    pub target_unit: String,
    pub value: Decimal,
    pub at_time: u64,
}

/// Certificate binding an explicit policy, input, output unit pair, and claimed
/// exact target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitConversionCertificate {
    pub policy: UnitConversionPolicy,
    pub input: UnitConversionInput,
    pub source_unit: String,
    pub target_unit: String,
    pub target_value: Decimal,
}

fn pow10(exp: u32) -> BigInt {
    BigInt::from(10u32).pow(exp)
}

fn big_abs(value: &BigInt) -> BigInt {
    if value.sign() == Sign::Minus {
        -value
    } else {
        value.clone()
    }
}

fn big_gcd(mut a: BigInt, mut b: BigInt) -> BigInt {
    a = big_abs(&a);
    b = big_abs(&b);
    while b.sign() != Sign::NoSign {
        let remainder = &a % &b;
        a = b;
        b = remainder;
    }
    a
}

/// Exact decimal product as `(mantissa * factor_mantissa, scale_sum)`.
fn exact_product(decimal: Decimal, factor: Decimal) -> (BigInt, u32) {
    (
        BigInt::from(decimal.mantissa()) * BigInt::from(factor.mantissa()),
        decimal.scale() + factor.scale(),
    )
}

/// Compare two exact rationals represented as `mantissa / 10^scale`.
fn exact_scaled_equal(left: (BigInt, u32), right: (BigInt, u32)) -> bool {
    match left.1.cmp(&right.1) {
        Ordering::Equal => left.0 == right.0,
        Ordering::Less => left.0 * pow10(right.1 - left.1) == right.0,
        Ordering::Greater => left.0 == right.0 * pow10(left.1 - right.1),
    }
}

fn preconditions_hold(policy: &UnitConversionPolicy, input: &UnitConversionInput) -> bool {
    policy.is_well_formed()
        && input.dimension == policy.source_dimension
        && input.source_unit == policy.source_unit
        && input.target_unit == policy.target_unit
        && policy.in_window(input.at_time)
}

fn certificate_units_match(certificate: &UnitConversionCertificate) -> bool {
    certificate.source_unit == certificate.policy.source_unit
        && certificate.target_unit == certificate.policy.target_unit
        && certificate.source_unit == certificate.input.source_unit
        && certificate.target_unit == certificate.input.target_unit
}

/// Exact rational target: `(value * rate_num) / rate_den` with no intermediate
/// rounding. Returns `Some` only when the result is exactly representable as a
/// `Decimal` (scale <= 28 and 96-bit mantissa).
fn exact_decimal_target(
    policy: &UnitConversionPolicy,
    input: &UnitConversionInput,
) -> Option<Decimal> {
    let source = BigInt::from(input.value.mantissa());
    let rate_num = BigInt::from(policy.rate_num.mantissa());
    let rate_den = BigInt::from(policy.rate_den.mantissa());
    let mut numerator = source * rate_num * pow10(policy.rate_den.scale());
    let mut denominator = rate_den * pow10(input.value.scale() + policy.rate_num.scale());
    if numerator.sign() == Sign::NoSign {
        return Some(Decimal::ZERO);
    }

    let gcd = big_gcd(numerator.clone(), denominator.clone());
    if gcd.sign() != Sign::NoSign {
        numerator /= &gcd;
        denominator /= &gcd;
    }

    let two = BigInt::from(2u32);
    let five = BigInt::from(5u32);
    let mut twos = 0u32;
    let mut fives = 0u32;
    while (&denominator % &two).sign() == Sign::NoSign {
        denominator /= &two;
        twos += 1;
    }
    while (&denominator % &five).sign() == Sign::NoSign {
        denominator /= &five;
        fives += 1;
    }
    if denominator != BigInt::from(1u32) {
        return None;
    }

    let mut scale = twos.max(fives);
    let mut scaled_num =
        numerator * BigInt::from(2u32).pow(scale - twos) * BigInt::from(5u32).pow(scale - fives);
    let ten = BigInt::from(10u32);
    while scale > 0 && (&scaled_num % &ten).sign() == Sign::NoSign {
        scaled_num /= &ten;
        scale -= 1;
    }
    if scale > Decimal::MAX_SCALE {
        return None;
    }
    let max_mantissa = BigInt::from(Decimal::MAX.mantissa());
    if big_abs(&scaled_num) > max_mantissa {
        return None;
    }
    let mantissa = i128::try_from(&scaled_num).ok()?;
    Decimal::try_from_i128_with_scale(mantissa, scale).ok()
}

/// Compute the exact target with BigInt rational arithmetic. Returns `None` if
/// the policy/input preconditions fail or the result is not exactly
/// representable as a `Decimal`.
pub fn try_exact_unit_conversion(
    policy: &UnitConversionPolicy,
    input: &UnitConversionInput,
) -> Option<Decimal> {
    if !preconditions_hold(policy, input) {
        return None;
    }
    exact_decimal_target(policy, input)
}

fn cross_equality_holds(certificate: &UnitConversionCertificate) -> bool {
    exact_scaled_equal(
        exact_product(certificate.target_value, certificate.policy.rate_den),
        exact_product(certificate.input.value, certificate.policy.rate_num),
    )
}

impl UnitConversionCertificate {
    /// Recompute the exact target from the bound policy and input; `None` on
    /// precondition failure or when the exact result is not representable as a
    /// `Decimal`.
    pub fn try_target(&self) -> Option<Decimal> {
        try_exact_unit_conversion(&self.policy, &self.input)
    }

    /// Valid iff policy/input/output units and preconditions hold, the claimed
    /// target satisfies the exact rational cross-multiplication equality, and
    /// the independently recomputed exact target matches it.
    pub fn is_valid(&self) -> bool {
        preconditions_hold(&self.policy, &self.input)
            && certificate_units_match(self)
            && cross_equality_holds(self)
            && self.try_target() == Some(self.target_value)
    }

    /// Valid and the policy authority matches the caller's expected authority.
    pub fn is_valid_for_authority(&self, expected_authority: &str) -> bool {
        self.is_valid() && self.policy.authority == expected_authority
    }

    /// Build an exact certificate from an explicit policy and input; `None` on
    /// precondition failure or when the exact result is not representable.
    pub fn recompute(policy: UnitConversionPolicy, input: UnitConversionInput) -> Option<Self> {
        let target_value = try_exact_unit_conversion(&policy, &input)?;
        Some(Self {
            source_unit: policy.source_unit.clone(),
            target_unit: policy.target_unit.clone(),
            policy,
            input,
            target_value,
        })
    }
}

/// Explicit rounding mode for the separate quantization layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RoundingMode {
    HalfEven,
    TowardZero,
}

/// Quantized value with explicit scale and rounding metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuantizedValue {
    pub value: Decimal,
    pub scale: u32,
    pub rounding: RoundingMode,
}

impl QuantizedValue {
    /// Scale metadata must agree with the stored Decimal scale.
    pub fn scale_metadata_matches(&self) -> bool {
        self.scale <= Decimal::MAX_SCALE && self.value.scale() == self.scale
    }
}

fn round_magnitude(magnitude: BigInt, divisor: BigInt, rounding: RoundingMode) -> BigInt {
    if divisor == BigInt::from(1u32) {
        return magnitude;
    }
    let quotient = &magnitude / &divisor;
    let remainder = &magnitude % &divisor;
    let round_up = match rounding {
        RoundingMode::TowardZero => false,
        RoundingMode::HalfEven => {
            let twice = &remainder * BigInt::from(2u32);
            match twice.cmp(&divisor) {
                Ordering::Less => false,
                Ordering::Greater => true,
                Ordering::Equal => (&quotient % BigInt::from(2u32)).sign() != Sign::NoSign,
            }
        }
    };
    if round_up {
        quotient + BigInt::from(1u32)
    } else {
        quotient
    }
}

/// Quantize a decimal value to an explicit scale with explicit rounding.
///
/// Returns `None` when `scale > 28` or the quantized 96-bit mantissa would
/// overflow the `Decimal` range. The result's `value.scale()` and `scale` field
/// both equal the requested scale.
pub fn quantize_unit_value(
    value: Decimal,
    scale: u32,
    rounding: RoundingMode,
) -> Option<QuantizedValue> {
    if scale > Decimal::MAX_SCALE {
        return None;
    }
    let mantissa = BigInt::from(value.mantissa());
    let source_scale = value.scale();
    let rounded = if scale >= source_scale {
        mantissa * pow10(scale - source_scale)
    } else {
        let divisor = pow10(source_scale - scale);
        let negative = mantissa.sign() == Sign::Minus;
        let magnitude = big_abs(&mantissa);
        let rounded_magnitude = round_magnitude(magnitude, divisor, rounding);
        if negative && rounded_magnitude.sign() != Sign::NoSign {
            -rounded_magnitude
        } else {
            rounded_magnitude
        }
    };
    let max_mantissa = BigInt::from(Decimal::MAX.mantissa());
    if big_abs(&rounded) > max_mantissa {
        return None;
    }
    let rounded_mantissa = i128::try_from(&rounded).ok()?;
    let quantized = Decimal::try_from_i128_with_scale(rounded_mantissa, scale).ok()?;
    Some(QuantizedValue {
        value: quantized,
        scale,
        rounding,
    })
}
