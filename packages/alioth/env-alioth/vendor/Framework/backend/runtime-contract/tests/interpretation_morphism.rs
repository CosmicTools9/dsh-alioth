//! Cross-namespace interpretation alignment and migration/merge certificate
//! coverage: identity/composition, legal migration reusing the existing
//! divergence audit, fail-closed conflicts, namespace locality, and explicit
//! non-goals (no truth adjudication, no cross-namespace global dedup).

use runtime_contract::refinement::{
    evaluate_cross_namespace_divergence, CrossNamespaceDivergenceReport, CrossNamespaceRow,
};

fn row(
    namespace: &str,
    credential: &str,
    coordinates: &str,
    fact_source: &str,
    fact_digest: &str,
) -> CrossNamespaceRow {
    CrossNamespaceRow {
        namespace: namespace.to_string(),
        credential: credential.to_string(),
        coordinates: coordinates.to_string(),
        fact_source: fact_source.to_string(),
        fact_digest: fact_digest.to_string(),
    }
}

#[test]
fn identity_alignment_preserves_keys_facts_and_is_namespace_local() {
    let identity = CrossNamespaceRow::identity_alignment("WZ");
    assert_eq!(identity.source_namespace(), "WZ");
    assert_eq!(identity.target_namespace(), "WZ");
    let source = row("WZ", "c", "x", "s", "d");
    assert_eq!(identity.map_row(&source), Some(source.clone()));
    assert!(identity.map_row(&row("SE", "c", "x", "s", "d")).is_none());

    let alignment = CrossNamespaceRow::translation_alignment(
        "WZ",
        "SE",
        &[("c", "x", "c", "y"), ("d", "u", "d", "v")],
    );
    assert_eq!(alignment.source_namespace(), "WZ");
    assert_eq!(alignment.target_namespace(), "SE");
    assert_eq!(
        alignment.map_row(&source),
        Some(row("SE", "c", "y", "s", "d"))
    );
    // Out-of-scope namespace, unknown key: no mapping, never a silent identity.
    assert!(alignment.map_row(&row("SE", "c", "x", "s", "d")).is_none());
    assert!(alignment
        .map_row(&row("WZ", "c", "missing", "s", "d"))
        .is_none());
    assert!(alignment
        .map_row(&row("OTHER", "c", "x", "s", "d"))
        .is_none());
}

#[test]
fn alignment_composition_composes_maps_and_requires_contiguous_namespaces() {
    let first = CrossNamespaceRow::translation_alignment(
        "WZ",
        "SE",
        &[("c", "x", "c", "y"), ("d", "u", "d", "v")],
    );
    let second = CrossNamespaceRow::translation_alignment(
        "SE",
        "SE2",
        &[("c", "y", "c", "z"), ("d", "v", "d", "w")],
    );
    let composed = first
        .compose(&second)
        .expect("contiguous namespaces compose");
    assert_eq!(composed.source_namespace(), "WZ");
    assert_eq!(composed.target_namespace(), "SE2");
    let source = row("WZ", "c", "x", "s", "d");
    assert_eq!(
        composed.map_row(&source),
        Some(row("SE2", "c", "z", "s", "d"))
    );
    let other = row("WZ", "d", "u", "s2", "d2");
    let chained = second
        .map_row(&first.map_row(&other).expect("first maps"))
        .expect("second maps");
    assert_eq!(composed.map_row(&other), Some(chained));

    // Identity laws on the alignment representation.
    let id_wz = CrossNamespaceRow::identity_alignment("WZ");
    let id_se = CrossNamespaceRow::identity_alignment("SE");
    assert_eq!(id_wz.compose(&first), Some(first.clone()));
    assert_eq!(first.compose(&id_se), Some(first.clone()));

    // Discontinuous middle namespace fails closed.
    let mismatch = first.compose(&CrossNamespaceRow::translation_alignment(
        "OTHER",
        "SE2",
        &[("c", "y", "c", "z")],
    ));
    assert!(mismatch.is_none());

    // Composition with a partial explicit map drops keys that lack a second
    // mapping; the composed alignment is fail-closed for those keys.
    let partial = first
        .compose(&CrossNamespaceRow::translation_alignment(
            "SE",
            "SE2",
            &[("c", "y", "c", "z")],
        ))
        .expect("namespace pair matches");
    assert_eq!(
        partial.map_row(&source),
        Some(row("SE2", "c", "z", "s", "d"))
    );
    assert!(partial.map_row(&other).is_none());
}

#[test]
fn legal_alignment_migrates_and_merge_reuses_existing_divergence_audit() {
    let alignment = CrossNamespaceRow::translation_alignment("WZ", "SE", &[("c", "x", "c", "x")]);
    let source = vec![row("WZ", "c", "x", "s1", "d1")];
    let target = vec![
        row("SE", "c", "x", "s1", "d1"),
        row("SE", "k", "t", "s2", "d2"),
    ];
    let certificate =
        CrossNamespaceRow::migration_certificate(alignment, source.clone(), target.clone());
    assert!(certificate.scope_valid());
    assert!(certificate.alignment_complete());
    assert!(!certificate.merged_fact_conflict());
    assert!(!certificate.conflict());
    assert!(certificate.is_valid());

    let migrated = certificate
        .try_migrate()
        .expect("valid certificate migrates");
    assert_eq!(migrated, vec![row("SE", "c", "x", "s1", "d1")]);

    let merged = certificate.try_merge().expect("valid certificate merges");
    assert_eq!(
        merged,
        vec![
            row("SE", "c", "x", "s1", "d1"),
            row("SE", "k", "t", "s2", "d2"),
            row("SE", "c", "x", "s1", "d1"),
        ]
    );

    // Reuse the existing evaluator and recomputation-bound report judgment.
    let evaluation = evaluate_cross_namespace_divergence(&merged);
    assert_eq!(evaluation.scanned_rows, 3);
    assert_eq!(evaluation.group_count, 2);
    assert_eq!(evaluation.divergent_key_count, 0);
    let report = certificate
        .merged_report()
        .expect("valid certificate yields a report");
    assert!(report.is_valid());
    assert!(report.is_zero_divergence());
    assert_eq!(report.rows, merged);

    // Migration into an empty target is legal too.
    let empty_target = CrossNamespaceRow::migration_certificate(
        CrossNamespaceRow::translation_alignment("WZ", "SE", &[("c", "x", "c", "x")]),
        vec![row("WZ", "c", "x", "s1", "d1")],
        Vec::new(),
    );
    assert!(empty_target.is_valid());
    assert_eq!(
        empty_target.try_migrate().expect("migrates"),
        vec![row("SE", "c", "x", "s1", "d1")]
    );
    assert_eq!(
        empty_target.try_merge().expect("merges"),
        vec![row("SE", "c", "x", "s1", "d1")]
    );

    // Same-namespace identity migration preserves the row verbatim.
    let identity = CrossNamespaceRow::migration_certificate(
        CrossNamespaceRow::identity_alignment("SE"),
        vec![row("SE", "c", "x", "s", "d")],
        Vec::new(),
    );
    assert!(identity.is_valid());
    assert_eq!(
        identity.try_migrate().expect("identity migrates"),
        vec![row("SE", "c", "x", "s", "d")]
    );
}

#[test]
fn conflicts_fail_closed_without_adjudicating_truth() {
    let alignment = CrossNamespaceRow::translation_alignment("WZ", "SE", &[("c", "x", "c", "x")]);
    let source = vec![row("WZ", "c", "x", "s1", "d1")];
    let target = vec![row("SE", "c", "x", "s1", "d2")];
    let certificate =
        CrossNamespaceRow::migration_certificate(alignment, source.clone(), target.clone());
    assert!(certificate.merged_fact_conflict());
    assert!(certificate.conflict());
    assert!(!certificate.is_valid());
    assert!(certificate.try_migrate().is_none());
    assert!(certificate.try_merge().is_none());
    assert!(certificate.merged_report().is_none());
    // No side chosen and inputs unchanged.
    assert_eq!(certificate.source_rows(), source.as_slice());
    assert_eq!(certificate.target_rows(), target.as_slice());

    // Same key but differing fact source is rejected as well.
    let source_conflict = CrossNamespaceRow::migration_certificate(
        CrossNamespaceRow::identity_alignment("SE"),
        vec![row("SE", "c", "x", "s1", "d1")],
        vec![row("SE", "c", "x", "s2", "d1")],
    );
    assert!(source_conflict.merged_fact_conflict());
    assert!(!source_conflict.is_valid());
    assert!(source_conflict.try_migrate().is_none());

    // Internal target conflict is rejected fail-closed.
    let target_conflict = CrossNamespaceRow::migration_certificate(
        CrossNamespaceRow::identity_alignment("SE"),
        vec![row("SE", "c", "x", "s1", "d1")],
        vec![
            row("SE", "c", "x", "s1", "d1"),
            row("SE", "c", "x", "s1", "d2"),
        ],
    );
    assert!(target_conflict.merged_fact_conflict());
    assert!(!target_conflict.is_valid());

    // Different group keys may legitimately differ across namespaces.
    let compatible = CrossNamespaceRow::migration_certificate(
        CrossNamespaceRow::translation_alignment("WZ", "SE", &[("c", "x", "c", "x")]),
        vec![row("WZ", "c", "x", "s1", "d1")],
        vec![row("SE", "c", "y", "s2", "d2")],
    );
    assert!(!compatible.merged_fact_conflict());
    assert!(compatible.is_valid());
}

#[test]
fn namespaces_are_local_and_out_of_scope_or_incomplete_alignments_fail_closed() {
    let alignment = CrossNamespaceRow::translation_alignment("WZ", "SE", &[("c", "x", "c", "x")]);

    // Source row outside from_namespace is rejected.
    let foreign_source = CrossNamespaceRow::migration_certificate(
        CrossNamespaceRow::identity_alignment("SE"),
        vec![row("WZ", "c", "x", "s", "d")],
        vec![row("SE", "c", "x", "s", "d")],
    );
    assert!(!foreign_source.scope_valid());
    assert!(!foreign_source.is_valid());
    assert!(foreign_source.conflict());
    assert!(foreign_source.try_migrate().is_none());

    // Target row outside to_namespace is rejected.
    let foreign_target = CrossNamespaceRow::migration_certificate(
        CrossNamespaceRow::identity_alignment("SE"),
        vec![row("SE", "c", "x", "s", "d")],
        vec![row("WZ", "c", "x", "s", "d")],
    );
    assert!(!foreign_target.scope_valid());
    assert!(!foreign_target.is_valid());
    assert!(foreign_target.try_migrate().is_none());

    // Explicit alignment missing the source key fails closed.
    let incomplete = CrossNamespaceRow::migration_certificate(
        CrossNamespaceRow::translation_alignment("WZ", "SE", &[("c", "y", "c", "y")]),
        vec![row("WZ", "c", "x", "s", "d")],
        Vec::new(),
    );
    assert!(!incomplete.alignment_complete());
    assert!(!incomplete.is_valid());
    assert!(incomplete.conflict());
    assert!(incomplete.try_migrate().is_none());

    // Mapping only applies to the declared source namespace.
    assert!(alignment.map_row(&row("WZ", "c", "x", "s", "d")).is_some());
    assert!(alignment
        .map_row(&row("OTHER", "c", "x", "s", "d"))
        .is_none());
    assert!(alignment.map_row(&row("SE", "c", "x", "s", "d")).is_none());

    // Existing divergence audit is independent of any alignment: an unrelated
    // namespace is neither merged nor globally deduplicated.
    let report = CrossNamespaceDivergenceReport::recompute(vec![
        row("WZ", "c", "x", "s1", "d1"),
        row("OTHER", "c", "x", "s2", "d2"),
    ]);
    assert_eq!(report.divergent_key_count, 1);
    assert!(!report.is_zero_divergence());

    // A certificate scoped to WZ -> SE only touches its own source rows.
    let scoped = CrossNamespaceRow::migration_certificate(
        alignment,
        vec![row("WZ", "c", "x", "s1", "d1")],
        Vec::new(),
    );
    let merged = scoped.try_merge().expect("scoped migration is valid");
    assert_eq!(merged, vec![row("SE", "c", "x", "s1", "d1")]);
    assert!(merged.iter().all(|r| r.namespace == "SE"));
}
