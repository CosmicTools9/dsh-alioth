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

/// Nested `(credential, coordinates) -> (target credential, target coordinates)`
/// map. Lookup borrows row keys directly so validation allocates nothing.
type NestedKeyMap = BTreeMap<String, BTreeMap<String, (String, String)>>;

/// Cross-namespace interpretation alignment over metadata rows.
///
/// An alignment is scoped to exactly one `(from_namespace, to_namespace)` pair.
/// `map_row` maps only rows whose namespace equals `from_namespace`; all other
/// namespaces return `None` and are never rewritten. Facts (`fact_source`,
/// `fact_digest`) are preserved verbatim. Identity alignments preserve keys;
/// explicit alignments may translate `(credential, coordinates)` keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossNamespaceAlignment {
    from_namespace: String,
    to_namespace: String,
    identity_keys: bool,
    key_map: NestedKeyMap,
}

impl CrossNamespaceAlignment {
    fn identity(namespace: &str) -> Self {
        Self {
            from_namespace: namespace.to_string(),
            to_namespace: namespace.to_string(),
            identity_keys: true,
            key_map: BTreeMap::new(),
        }
    }

    fn translation(
        from_namespace: &str,
        to_namespace: &str,
        pairs: &[(&str, &str, &str, &str)],
    ) -> Self {
        let mut key_map: NestedKeyMap = BTreeMap::new();
        for (source_credential, source_coordinates, target_credential, target_coordinates) in pairs
        {
            key_map
                .entry((*source_credential).to_string())
                .or_default()
                .insert(
                    (*source_coordinates).to_string(),
                    (
                        (*target_credential).to_string(),
                        (*target_coordinates).to_string(),
                    ),
                );
        }
        Self {
            from_namespace: from_namespace.to_string(),
            to_namespace: to_namespace.to_string(),
            identity_keys: false,
            key_map,
        }
    }

    /// Source namespace this alignment is declared for.
    pub fn source_namespace(&self) -> &str {
        &self.from_namespace
    }

    /// Target namespace this alignment maps into.
    pub fn target_namespace(&self) -> &str {
        &self.to_namespace
    }

    fn mapped_key<'a>(&'a self, row: &'a CrossNamespaceRow) -> Option<(&'a str, &'a str)> {
        if row.namespace != self.from_namespace {
            return None;
        }
        if self.identity_keys {
            return Some((row.credential.as_str(), row.coordinates.as_str()));
        }
        let target = self
            .key_map
            .get(&row.credential)
            .and_then(|inner| inner.get(&row.coordinates))?;
        Some((target.0.as_str(), target.1.as_str()))
    }

    /// Point mapping for one metadata row.
    ///
    /// Returns `None` for any row outside `from_namespace` (namespace locality)
    /// or for a key missing from an explicit key map (fail-closed).
    pub fn map_row(&self, row: &CrossNamespaceRow) -> Option<CrossNamespaceRow> {
        let (credential, coordinates) = self.mapped_key(row)?;
        Some(CrossNamespaceRow {
            namespace: self.to_namespace.clone(),
            credential: credential.to_string(),
            coordinates: coordinates.to_string(),
            fact_source: row.fact_source.clone(),
            fact_digest: row.fact_digest.clone(),
        })
    }

    /// Compose this alignment with `next`, requiring
    /// `self.to_namespace == next.from_namespace`; otherwise `None`.
    pub fn compose(&self, next: &CrossNamespaceAlignment) -> Option<CrossNamespaceAlignment> {
        if self.to_namespace != next.from_namespace {
            return None;
        }
        if self.identity_keys && next.identity_keys {
            return Some(CrossNamespaceAlignment {
                from_namespace: self.from_namespace.clone(),
                to_namespace: next.to_namespace.clone(),
                identity_keys: true,
                key_map: BTreeMap::new(),
            });
        }
        if next.identity_keys {
            return Some(CrossNamespaceAlignment {
                from_namespace: self.from_namespace.clone(),
                to_namespace: next.to_namespace.clone(),
                identity_keys: false,
                key_map: self.key_map.clone(),
            });
        }
        if self.identity_keys {
            return Some(CrossNamespaceAlignment {
                from_namespace: self.from_namespace.clone(),
                to_namespace: next.to_namespace.clone(),
                identity_keys: false,
                key_map: next.key_map.clone(),
            });
        }
        let mut key_map: NestedKeyMap = BTreeMap::new();
        for (source_credential, source_coordinates) in &self.key_map {
            for (source_coordinate, middle) in source_coordinates {
                if let Some(target) = next
                    .key_map
                    .get(&middle.0)
                    .and_then(|inner| inner.get(&middle.1))
                {
                    key_map
                        .entry(source_credential.clone())
                        .or_default()
                        .insert(source_coordinate.clone(), target.clone());
                }
            }
        }
        Some(CrossNamespaceAlignment {
            from_namespace: self.from_namespace.clone(),
            to_namespace: next.to_namespace.clone(),
            identity_keys: false,
            key_map,
        })
    }
}

/// Migration/merge certificate over authorized metadata rows.
///
/// The certificate binds an explicit namespace alignment, source rows, and
/// target rows. Validity is fail-closed: source rows must be scoped to
/// `from_namespace`, target rows to `to_namespace`, every source row must map
/// through the alignment, and the merged candidate (target rows plus migrated
/// source rows) must not contain same-key rows with differing
/// `(fact_source, fact_digest)`. Conflicts are rejected, never adjudicated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossNamespaceMigrationCertificate {
    alignment: CrossNamespaceAlignment,
    source_rows: Vec<CrossNamespaceRow>,
    target_rows: Vec<CrossNamespaceRow>,
}

impl CrossNamespaceMigrationCertificate {
    fn new(
        alignment: CrossNamespaceAlignment,
        source_rows: Vec<CrossNamespaceRow>,
        target_rows: Vec<CrossNamespaceRow>,
    ) -> Self {
        Self {
            alignment,
            source_rows,
            target_rows,
        }
    }

    /// Alignment carried by this certificate.
    pub fn alignment(&self) -> &CrossNamespaceAlignment {
        &self.alignment
    }

    /// Source rows bound to the certificate.
    pub fn source_rows(&self) -> &[CrossNamespaceRow] {
        &self.source_rows
    }

    /// Target rows bound to the certificate.
    pub fn target_rows(&self) -> &[CrossNamespaceRow] {
        &self.target_rows
    }

    /// Namespace locality: every source row is in `from_namespace` and every
    /// target row is in `to_namespace`.
    pub fn scope_valid(&self) -> bool {
        self.source_rows
            .iter()
            .all(|row| row.namespace == self.alignment.from_namespace)
            && self
                .target_rows
                .iter()
                .all(|row| row.namespace == self.alignment.to_namespace)
    }

    /// Alignment completeness: every source row has a mapped key in the
    /// declared namespace pair. Explicit key maps missing a key fail here.
    pub fn alignment_complete(&self) -> bool {
        self.source_rows
            .iter()
            .all(|row| self.alignment.mapped_key(row).is_some())
    }

    fn fact_conflict_inner(&self) -> bool {
        let mut first_by_key: BTreeMap<(&str, &str), (&str, &str)> = BTreeMap::new();
        for row in &self.target_rows {
            let key = (row.credential.as_str(), row.coordinates.as_str());
            let fact = (row.fact_source.as_str(), row.fact_digest.as_str());
            if let Some(existing) = first_by_key.get(&key) {
                if *existing != fact {
                    return true;
                }
            } else {
                first_by_key.insert(key, fact);
            }
        }
        for row in &self.source_rows {
            let Some(key) = self.alignment.mapped_key(row) else {
                return true;
            };
            let fact = (row.fact_source.as_str(), row.fact_digest.as_str());
            if let Some(existing) = first_by_key.get(&key) {
                if *existing != fact {
                    return true;
                }
            } else {
                first_by_key.insert(key, fact);
            }
        }
        false
    }

    /// Same-key fact conflict among target rows plus migrated source rows.
    /// Returns `false` when scope or alignment completeness already fails (see
    /// `is_valid`/`conflict` for the fail-closed aggregate).
    pub fn merged_fact_conflict(&self) -> bool {
        self.scope_valid() && self.alignment_complete() && self.fact_conflict_inner()
    }

    /// Valid certificate: namespace-local, alignment-complete, conflict-free.
    pub fn is_valid(&self) -> bool {
        self.scope_valid() && self.alignment_complete() && !self.fact_conflict_inner()
    }

    /// Any rejection reason, fail-closed.
    pub fn conflict(&self) -> bool {
        !self.is_valid()
    }

    /// Migrate source rows into the target namespace. Fail-closed: `None`
    /// unless the certificate is valid.
    pub fn try_migrate(&self) -> Option<Vec<CrossNamespaceRow>> {
        if !self.is_valid() {
            return None;
        }
        self.source_rows
            .iter()
            .map(|row| self.alignment.map_row(row))
            .collect()
    }

    /// Merge target rows with migrated source rows. Fail-closed: `None` unless
    /// the certificate is valid.
    pub fn try_merge(&self) -> Option<Vec<CrossNamespaceRow>> {
        let migrated = self.try_migrate()?;
        let mut merged = Vec::with_capacity(self.target_rows.len() + migrated.len());
        merged.extend(self.target_rows.iter().cloned());
        merged.extend(migrated);
        Some(merged)
    }

    /// Reuse the existing divergence report over the merged rows.
    /// `None` when the certificate is invalid; otherwise the recomputed report
    /// must be valid and (for same-namespace merged rows) zero-divergence.
    pub fn merged_report(&self) -> Option<CrossNamespaceDivergenceReport> {
        self.try_merge()
            .map(CrossNamespaceDivergenceReport::recompute)
    }
}

impl CrossNamespaceRow {
    /// Construct the identity alignment for one namespace (keys and facts
    /// preserved; namespace remains the same).
    pub fn identity_alignment(namespace: &str) -> CrossNamespaceAlignment {
        CrossNamespaceAlignment::identity(namespace)
    }

    /// Construct an explicit key-translation alignment between two namespaces.
    /// Each tuple is `(source credential, source coordinates, target
    /// credential, target coordinates)`.
    pub fn translation_alignment(
        from_namespace: &str,
        to_namespace: &str,
        pairs: &[(&str, &str, &str, &str)],
    ) -> CrossNamespaceAlignment {
        CrossNamespaceAlignment::translation(from_namespace, to_namespace, pairs)
    }

    /// Construct a migration/merge certificate bound to its input rows.
    pub fn migration_certificate(
        alignment: CrossNamespaceAlignment,
        source_rows: Vec<CrossNamespaceRow>,
        target_rows: Vec<CrossNamespaceRow>,
    ) -> CrossNamespaceMigrationCertificate {
        CrossNamespaceMigrationCertificate::new(alignment, source_rows, target_rows)
    }
}
