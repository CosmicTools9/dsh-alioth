use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// A persisted balance transition: `after = before + income - outgo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BalanceTransition {
    pub before: Decimal,
    pub income: Decimal,
    pub outgo: Decimal,
    pub after: Decimal,
}

impl BalanceTransition {
    /// Reconstruct the opening balance without a floating-point round trip.
    /// Returns `None` when the reconstruction overflows `Decimal` bounds.
    pub fn try_from_after(after: Decimal, income: Decimal, outgo: Decimal) -> Option<Self> {
        let before = after.checked_sub(income)?.checked_add(outgo)?;
        Some(Self {
            before,
            income,
            outgo,
            after,
        })
    }

    pub fn try_from_after_f64(after: f64, income: f64, outgo: f64) -> Result<Self, &'static str> {
        let after = Decimal::from_f64(after).ok_or("after 非有限")?;
        let income = Decimal::from_f64(income).ok_or("income 非有限")?;
        let outgo = Decimal::from_f64(outgo).ok_or("outgo 非有限")?;
        Self::try_from_after(after, income, outgo).ok_or("Decimal 溢出")
    }

    pub fn is_valid(&self) -> bool {
        self.before
            .checked_add(self.income)
            .and_then(|total| total.checked_sub(self.outgo))
            == Some(self.after)
    }
}

/// A two-account transfer certificate. Equal valuation is explicit: unequal
/// income/outgo never acquires a conservation claim merely because two legs exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferCertificate {
    pub source_before: Decimal,
    pub source_after: Decimal,
    pub dest_before: Decimal,
    pub dest_after: Decimal,
    pub income: Decimal,
    pub outgo: Decimal,
}

impl TransferCertificate {
    pub fn is_valid(&self) -> bool {
        self.income == self.outgo
            && self.source_before.checked_sub(self.outgo) == Some(self.source_after)
            && self.dest_before.checked_add(self.income) == Some(self.dest_after)
    }
}
