use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// One independent stock-measure migration; no unit conversion is implied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasureTransition {
    pub before: Decimal,
    pub delta: Decimal,
    pub after: Decimal,
}

impl MeasureTransition {
    pub fn new(before: Decimal, delta: Decimal, after: Decimal) -> Self {
        Self {
            before,
            delta,
            after,
        }
    }

    /// Recompute the expected `after` value; `None` on `Decimal` overflow.
    pub fn try_after(&self) -> Option<Decimal> {
        self.before.checked_add(self.delta)
    }

    pub fn is_valid(&self) -> bool {
        self.try_after() == Some(self.after)
    }
}

/// The four supported measures are validated independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiMeasureCertificate {
    pub qty: MeasureTransition,
    pub weight: MeasureTransition,
    pub volume: MeasureTransition,
    pub amount: MeasureTransition,
}

impl MultiMeasureCertificate {
    pub fn is_valid(&self) -> bool {
        self.qty.is_valid()
            && self.weight.is_valid()
            && self.volume.is_valid()
            && self.amount.is_valid()
    }
}

/// A node and the independently recomputed totals of its direct children.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollupCertificate {
    pub incremental: Decimal,
    pub direct: Decimal,
    pub children: Vec<Decimal>,
    pub descendants_valid: bool,
}

impl RollupCertificate {
    pub fn new(
        incremental: Decimal,
        direct: Decimal,
        children: Vec<Decimal>,
        descendants_valid: bool,
    ) -> Self {
        Self {
            incremental,
            direct,
            children,
            descendants_valid,
        }
    }

    /// Fold direct plus every child with checked addition; `None` on overflow.
    pub fn try_fully_recomputed(&self) -> Option<Decimal> {
        self.children
            .iter()
            .try_fold(self.direct, |total, child| total.checked_add(*child))
    }

    pub fn is_valid(&self) -> bool {
        self.descendants_valid && self.try_fully_recomputed() == Some(self.incremental)
    }
}

/// Latest stocktake source and its materialized-view projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StocktakeCertificate {
    pub book: Decimal,
    pub counted: Decimal,
    pub projected_counted: Option<Decimal>,
    pub projected_variance: Option<Decimal>,
}

impl StocktakeCertificate {
    pub fn new(
        book: Decimal,
        counted: Decimal,
        projected_counted: Option<Decimal>,
        projected_variance: Option<Decimal>,
    ) -> Self {
        Self {
            book,
            counted,
            projected_counted,
            projected_variance,
        }
    }

    /// Checked `counted - book`; `None` on overflow.
    pub fn try_calibration_delta(&self) -> Option<Decimal> {
        self.counted.checked_sub(self.book)
    }

    pub fn is_valid(&self) -> bool {
        let Some(delta) = self.try_calibration_delta() else {
            return false;
        };
        self.projected_counted == Some(self.counted) && self.projected_variance == Some(delta)
    }
}

/// Explicit stocktake calibration voucher and its observed post-materialization value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StocktakeCalibrationCertificate {
    pub book_before: Decimal,
    pub counted: Decimal,
    pub voucher_delta: Decimal,
    pub book_after: Decimal,
}

impl StocktakeCalibrationCertificate {
    pub fn new(
        book_before: Decimal,
        counted: Decimal,
        voucher_delta: Decimal,
        book_after: Decimal,
    ) -> Self {
        Self {
            book_before,
            counted,
            voucher_delta,
            book_after,
        }
    }

    /// Checked `counted - book_before`; `None` on overflow.
    pub fn try_expected_delta(&self) -> Option<Decimal> {
        self.counted.checked_sub(self.book_before)
    }

    /// Checked `book_before + voucher_delta`; `None` on overflow.
    pub fn try_expected_book_after(&self) -> Option<Decimal> {
        self.book_before.checked_add(self.voucher_delta)
    }

    pub fn is_valid(&self) -> bool {
        let Some(expected_delta) = self.try_expected_delta() else {
            return false;
        };
        if self.voucher_delta != expected_delta {
            return false;
        }
        let Some(expected_after) = self.try_expected_book_after() else {
            return false;
        };
        self.book_after == expected_after && self.book_after == self.counted
    }
}

/// Fixed-snapshot source/view comparison for an explicitly audited refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MvRefreshCertificate {
    pub source_rows: u64,
    pub view_rows: u64,
    pub missing_rows: u64,
    pub extra_rows: u64,
    pub drifted_rows: u64,
}

impl MvRefreshCertificate {
    pub fn new(
        source_rows: u64,
        view_rows: u64,
        missing_rows: u64,
        extra_rows: u64,
        drifted_rows: u64,
    ) -> Self {
        Self {
            source_rows,
            view_rows,
            missing_rows,
            extra_rows,
            drifted_rows,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.source_rows == self.view_rows
            && self.missing_rows == 0
            && self.extra_rows == 0
            && self.drifted_rows == 0
    }
}
