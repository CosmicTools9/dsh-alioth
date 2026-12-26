use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Checked reference incremental fold; returns `None` on any `Decimal` overflow.
pub fn try_materialize_reference(before: Decimal, deltas: &[Decimal]) -> Option<Decimal> {
    deltas
        .iter()
        .try_fold(before, |accumulated, delta| accumulated.checked_add(*delta))
}

/// Checked reference full recomputation from source deltas; no materialized value is read.
pub fn try_recompute_reference(deltas: &[Decimal]) -> Option<Decimal> {
    try_materialize_reference(Decimal::ZERO, deltas)
}

/// Compares an observed incremental value with an independently recomputed value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializationCertificate {
    pub incremental: Decimal,
    pub fully_recomputed: Decimal,
}

impl MaterializationCertificate {
    pub fn is_valid(&self) -> bool {
        self.incremental == self.fully_recomputed
    }
}
