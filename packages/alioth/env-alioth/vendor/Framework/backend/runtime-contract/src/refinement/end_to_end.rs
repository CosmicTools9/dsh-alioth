//! End-to-end composed runtime refinement certificate.
//!
//! Pure-data composition of existing public certificates observed at the same
//! runtime seam: balance transition, two-account transfer, materialization
//! reconciliation, production snapshot identity, observed refresh lifecycle,
//! and Field binding. `is_valid` delegates to each component's own validator
//! and rejects the whole certificate when any component fails. It copies no
//! component rule and does not claim arbitrary Rust/SQL/PostgreSQL execution is
//! machine-refined.
//!
//! A double-entry valuation bridge builds the existing `TransferCertificate`
//! from balanced debit/credit valuations using checked `Decimal` arithmetic
//! (`v(M)` as `outgo`, `v(D)` as `income`), and can replace the transfer slot of
//! an end-to-end certificate without weakening fail-closed validation.

use rust_decimal::Decimal;

use super::{
    BalanceTransition, FieldBindingCertificate, MaterializationCertificate,
    ObservedRefreshCertificate, SnapshotIdentityCertificate, TransferCertificate,
};

impl TransferCertificate {
    /// Build the existing transfer certificate from double-entry valuation data.
    ///
    /// `source_before`/`dest_before` are the two-account balances before the
    /// transfer; `debit_valuation` is the Matter (debit) side total `v(M)` and
    /// `credit_valuation` is the Domain (credit) side total `v(D)`. An unbalanced
    /// pair returns `None`; all arithmetic is checked and returns `None` on
    /// overflow instead of panicking.
    pub fn try_from_double_entry(
        source_before: Decimal,
        dest_before: Decimal,
        debit_valuation: Decimal,
        credit_valuation: Decimal,
    ) -> Option<Self> {
        if debit_valuation != credit_valuation {
            return None;
        }
        let source_after = source_before.checked_sub(debit_valuation)?;
        let dest_after = dest_before.checked_add(credit_valuation)?;
        Some(Self {
            source_before,
            source_after,
            dest_before,
            dest_after,
            income: credit_valuation,
            outgo: debit_valuation,
        })
    }
}

impl EndToEndRefinementCertificate {
    /// Replace the transfer component with a certificate built from double-entry
    /// valuation data, keeping the other five observed components unchanged.
    /// Returns `None` when the double-entry valuations are unbalanced or the
    /// checked balance arithmetic overflows.
    pub fn try_with_double_entry_transfer(
        mut self,
        source_before: Decimal,
        dest_before: Decimal,
        debit_valuation: Decimal,
        credit_valuation: Decimal,
    ) -> Option<Self> {
        self.transfer = TransferCertificate::try_from_double_entry(
            source_before,
            dest_before,
            debit_valuation,
            credit_valuation,
        )?;
        Some(self)
    }
}

/// Composed certificate for one observed runtime seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndToEndRefinementCertificate {
    pub balance: BalanceTransition,
    pub transfer: TransferCertificate,
    pub materialization: MaterializationCertificate,
    pub snapshot_identity: SnapshotIdentityCertificate,
    pub observed_refresh: ObservedRefreshCertificate,
    pub field_binding: FieldBindingCertificate,
}

impl EndToEndRefinementCertificate {
    pub fn new(
        balance: BalanceTransition,
        transfer: TransferCertificate,
        materialization: MaterializationCertificate,
        snapshot_identity: SnapshotIdentityCertificate,
        observed_refresh: ObservedRefreshCertificate,
        field_binding: FieldBindingCertificate,
    ) -> Self {
        Self {
            balance,
            transfer,
            materialization,
            snapshot_identity,
            observed_refresh,
            field_binding,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.balance.is_valid()
            && self.transfer.is_valid()
            && self.materialization.is_valid()
            && self.snapshot_identity.is_valid()
            && self.observed_refresh.is_valid()
            && self.field_binding.valid()
    }
}
