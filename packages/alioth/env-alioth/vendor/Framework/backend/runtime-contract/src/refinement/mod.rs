//! Proof-carrying runtime refinement certificates.
//!
//! Lean proves the reference validators' soundness; Rust production seams
//! construct the same pure-data certificates. No DB, HTTP, or runtime executor
//! dependency is introduced here.

#[cfg(test)]
mod advanced;
mod advanced_runtime;
mod balance;
mod cross_namespace;
mod domain;
mod end_to_end;
mod field;
mod materialization;
mod observed_refresh;
mod production;
mod unit_conversion;

pub use advanced_runtime::{
    MeasureTransition, MultiMeasureCertificate, MvRefreshCertificate, RollupCertificate,
    StocktakeCalibrationCertificate, StocktakeCertificate,
};
pub use balance::{BalanceTransition, TransferCertificate};
pub use cross_namespace::{
    evaluate_cross_namespace_divergence, CrossNamespaceDivergenceReport, CrossNamespaceEvaluation,
    CrossNamespaceRow,
};
pub use domain::{DomainCoverageCertificate, ExchangeDomain};
pub use end_to_end::EndToEndRefinementCertificate;
pub use field::{FieldBinding, FieldBindingCertificate};
pub use materialization::{
    try_materialize_reference, try_recompute_reference, MaterializationCertificate,
};
pub use observed_refresh::{
    LockKind, ObservedRefreshCertificate, ObservedRefreshEvent, TxPhase, UnlockResult,
};
pub use production::{
    SnapshotExecutionCertificate, SnapshotIdentityCertificate, SnapshotState, SnapshotStep,
};
pub use unit_conversion::{
    quantize_unit_value, try_exact_unit_conversion, QuantizedValue, RoundingMode,
    UnitConversionCertificate, UnitConversionInput, UnitConversionPolicy,
};
