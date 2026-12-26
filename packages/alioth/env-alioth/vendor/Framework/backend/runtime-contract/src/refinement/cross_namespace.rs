//! Cross-namespace divergence audit over caller-authorized metadata rows.
//!
//! This module is a pure evaluator and report binder; it performs no I/O and
//! never sees fact bodies or mutable state. Input rows carry only `namespace`,
//! `credential`, `coordinates`, `fact_source`, and `fact_digest`.
//!
//! The grouping key is `(credential, coordinates)`. A key diverges only when
//! it contains rows from at least two namespaces whose `(fact_source,
//! fact_digest)` pairs differ. Same-namespace differences do not masquerade as
//! cross-namespace divergence, and different keys may legitimately differ.
//! Reports recompute their counts from the bound input rows, so a caller cannot
//! pass merely by pre-filling `divergent_key_count = 0`.
//!
//! This is an audit probe over authorized input, not a global uniqueness
//! constraint, a cross-namespace body read, or an automatic merge.

use std::collections::{btree_map::Entry, BTreeMap};

use serde::{Deserialize, Serialize};

/// Pure metadata row for cross-namespace divergence auditing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossNamespaceRow {
    pub namespace: String,
    pub credential: String,
    pub coordinates: String,
    pub fact_source: String,
    pub fact_digest: String,
}

impl CrossNamespaceRow {
    /// Grouping key `(credential, coordinates)` borrowed from the row.
    pub fn group_key(&self) -> (&str, &str) {
        (self.credential.as_str(), self.coordinates.as_str())
    }
}

/// Independently recomputed counts over a metadata row slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossNamespaceEvaluation {
    pub scanned_rows: u64,
    pub group_count: u64,
    pub divergent_key_count: u64,
}

fn as_u64(count: usize) -> u64 {
    u64::try_from(count).expect("metadata row count must fit in u64")
}

struct GroupAccumulator<'a> {
    first_namespace: &'a str,
    first_fact_source: &'a str,
    first_fact_digest: &'a str,
    multiple_namespaces: bool,
    multiple_facts: bool,
}

impl<'a> GroupAccumulator<'a> {
    fn new(row: &'a CrossNamespaceRow) -> Self {
        Self {
            first_namespace: row.namespace.as_str(),
            first_fact_source: row.fact_source.as_str(),
            first_fact_digest: row.fact_digest.as_str(),
            multiple_namespaces: false,
            multiple_facts: false,
        }
    }

    fn observe(&mut self, row: &CrossNamespaceRow) {
        if row.namespace != self.first_namespace {
            self.multiple_namespaces = true;
        }
        if row.fact_source != self.first_fact_source || row.fact_digest != self.first_fact_digest {
            self.multiple_facts = true;
        }
    }

    /// A key diverges iff it has both >=2 namespaces and >=2 distinct facts.
    /// Then some pair of rows differs in both namespace and fact; otherwise no
    /// cross-namespace pair can disagree.
    fn divergent(&self) -> bool {
        self.multiple_namespaces && self.multiple_facts
    }
}

/// Recompute scanned row, group key, and divergent key counts from metadata.
///
/// Duplicate rows are counted in `scanned_rows`, deduplicated for groups, and
/// cannot change whether a key diverges.
pub fn evaluate_cross_namespace_divergence(rows: &[CrossNamespaceRow]) -> CrossNamespaceEvaluation {
    let mut groups: BTreeMap<(&str, &str), GroupAccumulator<'_>> = BTreeMap::new();
    for row in rows {
        match groups.entry(row.group_key()) {
            Entry::Vacant(slot) => {
                slot.insert(GroupAccumulator::new(row));
            }
            Entry::Occupied(mut slot) => slot.get_mut().observe(row),
        }
    }
    let divergent_key_count = groups.values().filter(|group| group.divergent()).count();
    CrossNamespaceEvaluation {
        scanned_rows: as_u64(rows.len()),
        group_count: as_u64(groups.len()),
        divergent_key_count: as_u64(divergent_key_count),
    }
}

/// Report bound to its input rows; validity checks every claimed count against
/// an independent recomputation from `rows`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossNamespaceDivergenceReport {
    pub rows: Vec<CrossNamespaceRow>,
    pub scanned_rows: u64,
    pub group_count: u64,
    pub divergent_key_count: u64,
}

impl CrossNamespaceDivergenceReport {
    /// Build a report whose counts are computed from the supplied rows.
    pub fn recompute(rows: Vec<CrossNamespaceRow>) -> Self {
        let evaluation = evaluate_cross_namespace_divergence(&rows);
        Self {
            rows,
            scanned_rows: evaluation.scanned_rows,
            group_count: evaluation.group_count,
            divergent_key_count: evaluation.divergent_key_count,
        }
    }

    /// Independent recomputation over this report's bound input rows.
    pub fn recomputed(&self) -> CrossNamespaceEvaluation {
        evaluate_cross_namespace_divergence(&self.rows)
    }

    /// Valid iff all three claimed counts match the recomputation from `rows`.
    pub fn is_valid(&self) -> bool {
        self.recomputed()
            == CrossNamespaceEvaluation {
                scanned_rows: self.scanned_rows,
                group_count: self.group_count,
                divergent_key_count: self.divergent_key_count,
            }
    }

    /// Valid zero-divergence report: recomputed bound counts and zero divergent
    /// keys. Same-key cross-namespace rows therefore share source and digest.
    pub fn is_zero_divergence(&self) -> bool {
        self.is_valid() && self.divergent_key_count == 0
    }
}
