//! Cross-namespace metadata divergence audit coverage: pure authorized input,
//! recomputation-bound reports, and explicit non-global-constraint boundaries.

use runtime_contract::refinement::{
    evaluate_cross_namespace_divergence, CrossNamespaceDivergenceReport, CrossNamespaceEvaluation,
    CrossNamespaceRow,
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
fn empty_single_row_and_single_namespace_are_zero_divergence() {
    let empty = evaluate_cross_namespace_divergence(&[]);
    assert_eq!(
        empty,
        CrossNamespaceEvaluation {
            scanned_rows: 0,
            group_count: 0,
            divergent_key_count: 0,
        }
    );
    let empty_report = CrossNamespaceDivergenceReport::recompute(Vec::new());
    assert!(empty_report.is_valid());
    assert!(empty_report.is_zero_divergence());

    let one = vec![row("WZ", "c", "x", "s", "d")];
    let one_eval = evaluate_cross_namespace_divergence(&one);
    assert_eq!(one_eval.scanned_rows, 1);
    assert_eq!(one_eval.group_count, 1);
    assert_eq!(one_eval.divergent_key_count, 0);
    assert!(CrossNamespaceDivergenceReport::recompute(one).is_zero_divergence());

    let same_namespace = vec![
        row("WZ", "c", "x", "s1", "d1"),
        row("WZ", "c", "x", "s2", "d2"),
        row("WZ", "c", "y", "s1", "d1"),
    ];
    let same_eval = evaluate_cross_namespace_divergence(&same_namespace);
    assert_eq!(same_eval.scanned_rows, 3);
    assert_eq!(same_eval.group_count, 2);
    assert_eq!(same_eval.divergent_key_count, 0);
    assert!(CrossNamespaceDivergenceReport::recompute(same_namespace).is_zero_divergence());
}

#[test]
fn same_key_cross_namespace_requires_source_and_digest_agreement() {
    let agreeing = vec![row("WZ", "c", "x", "s", "d"), row("SE", "c", "x", "s", "d")];
    let agreeing_eval = evaluate_cross_namespace_divergence(&agreeing);
    assert_eq!(agreeing_eval.scanned_rows, 2);
    assert_eq!(agreeing_eval.group_count, 1);
    assert_eq!(agreeing_eval.divergent_key_count, 0);
    let agreeing_report = CrossNamespaceDivergenceReport::recompute(agreeing);
    assert!(agreeing_report.is_valid());
    assert!(agreeing_report.is_zero_divergence());

    let digest_diff = vec![
        row("WZ", "c", "x", "s", "d1"),
        row("SE", "c", "x", "s", "d2"),
    ];
    assert_eq!(
        evaluate_cross_namespace_divergence(&digest_diff).divergent_key_count,
        1
    );
    let digest_report = CrossNamespaceDivergenceReport::recompute(digest_diff);
    assert!(digest_report.is_valid());
    assert!(!digest_report.is_zero_divergence());

    let source_diff = vec![
        row("WZ", "c", "x", "s1", "d"),
        row("SE", "c", "x", "s2", "d"),
    ];
    assert_eq!(
        evaluate_cross_namespace_divergence(&source_diff).divergent_key_count,
        1
    );
}

#[test]
fn different_credentials_or_coordinates_may_differ_across_namespaces() {
    let rows = vec![
        row("WZ", "c1", "x", "s1", "d1"),
        row("SE", "c2", "x", "s2", "d2"),
        row("SE", "c1", "y", "s3", "d3"),
    ];
    let evaluation = evaluate_cross_namespace_divergence(&rows);
    assert_eq!(evaluation.scanned_rows, 3);
    assert_eq!(evaluation.group_count, 3);
    assert_eq!(evaluation.divergent_key_count, 0);
    assert!(CrossNamespaceDivergenceReport::recompute(rows).is_zero_divergence());
}

#[test]
fn same_namespace_differences_do_not_masquerade_as_cross_namespace_divergence() {
    let same_namespace = vec![
        row("WZ", "c", "x", "s1", "d1"),
        row("WZ", "c", "x", "s2", "d2"),
        row("WZ", "c", "x", "s1", "d1"),
    ];
    assert_eq!(
        evaluate_cross_namespace_divergence(&same_namespace).divergent_key_count,
        0
    );

    // Once another namespace shares the key, a same-namespace fact variant
    // forms a genuinely divergent cross-namespace pair.
    let mixed = vec![
        row("WZ", "c", "x", "s1", "d1"),
        row("WZ", "c", "x", "s2", "d2"),
        row("SE", "c", "x", "s1", "d1"),
    ];
    let evaluation = evaluate_cross_namespace_divergence(&mixed);
    assert_eq!(evaluation.scanned_rows, 3);
    assert_eq!(evaluation.group_count, 1);
    assert_eq!(evaluation.divergent_key_count, 1);
}

#[test]
fn duplicate_rows_count_in_scan_but_are_idempotent_for_groups_and_divergence() {
    let consistent_duplicates = vec![
        row("WZ", "c", "x", "s", "d"),
        row("SE", "c", "x", "s", "d"),
        row("WZ", "c", "x", "s", "d"),
        row("SE", "c", "x", "s", "d"),
    ];
    let consistent_eval = evaluate_cross_namespace_divergence(&consistent_duplicates);
    assert_eq!(consistent_eval.scanned_rows, 4);
    assert_eq!(consistent_eval.group_count, 1);
    assert_eq!(consistent_eval.divergent_key_count, 0);

    let divergent_duplicates = vec![
        row("WZ", "c", "x", "s1", "d1"),
        row("WZ", "c", "x", "s1", "d1"),
        row("SE", "c", "x", "s2", "d2"),
        row("SE", "c", "x", "s2", "d2"),
    ];
    let divergent_eval = evaluate_cross_namespace_divergence(&divergent_duplicates);
    assert_eq!(divergent_eval.scanned_rows, 4);
    assert_eq!(divergent_eval.group_count, 1);
    assert_eq!(divergent_eval.divergent_key_count, 1);
}

#[test]
fn unicode_metadata_groups_by_exact_credential_and_coordinates() {
    let divergent = vec![
        row("仓储/ζ", "凭据:α", "坐标/一", "来源-β", "摘要-γ"),
        row("经销/Ω", "凭据:α", "坐标/一", "来源-β", "摘要-δ"),
    ];
    let evaluation = evaluate_cross_namespace_divergence(&divergent);
    assert_eq!(evaluation.scanned_rows, 2);
    assert_eq!(evaluation.group_count, 1);
    assert_eq!(evaluation.divergent_key_count, 1);

    let agreeing = vec![
        row("仓储/ζ", "凭据:α", "坐标/一", "来源-β", "摘要-γ"),
        row("经销/Ω", "凭据:α", "坐标/一", "来源-β", "摘要-γ"),
    ];
    assert_eq!(
        evaluate_cross_namespace_divergence(&agreeing).divergent_key_count,
        0
    );

    let distinct_coordinates = vec![
        row("仓储/ζ", "凭据:α", "坐标/一", "来源-β", "摘要-γ"),
        row("经销/Ω", "凭据:α", "坐标/二", "来源-β", "摘要-δ"),
    ];
    let distinct_eval = evaluate_cross_namespace_divergence(&distinct_coordinates);
    assert_eq!(distinct_eval.group_count, 2);
    assert_eq!(distinct_eval.divergent_key_count, 0);
}

#[test]
fn prefilled_zero_report_is_rejected_by_input_recomputation() {
    let divergent_rows = vec![
        row("WZ", "c", "x", "s1", "d1"),
        row("SE", "c", "x", "s2", "d2"),
    ];
    let forged_zero = CrossNamespaceDivergenceReport {
        rows: divergent_rows.clone(),
        scanned_rows: 2,
        group_count: 1,
        divergent_key_count: 0,
    };
    assert!(!forged_zero.is_valid());
    assert!(!forged_zero.is_zero_divergence());

    let valid_divergent = CrossNamespaceDivergenceReport::recompute(divergent_rows.clone());
    assert!(valid_divergent.is_valid());
    assert_eq!(valid_divergent.divergent_key_count, 1);
    assert!(!valid_divergent.is_zero_divergence());

    let wrong_scan_count = CrossNamespaceDivergenceReport {
        rows: divergent_rows.clone(),
        scanned_rows: 1,
        ..valid_divergent.clone()
    };
    assert!(!wrong_scan_count.is_valid());

    let wrong_group_count = CrossNamespaceDivergenceReport {
        rows: divergent_rows,
        scanned_rows: 2,
        group_count: 2,
        divergent_key_count: 1,
    };
    assert!(!wrong_group_count.is_valid());
}

#[test]
fn divergent_keys_are_counted_per_key_not_per_row() {
    let rows = vec![
        row("WZ", "c", "x", "s1", "d1"),
        row("SE", "c", "x", "s1", "d1"),
        row("WZ", "c", "y", "s1", "d1"),
        row("SE", "c", "y", "s2", "d2"),
        row("SE", "c", "y", "s2", "d2"),
    ];
    let evaluation = evaluate_cross_namespace_divergence(&rows);
    assert_eq!(evaluation.scanned_rows, 5);
    assert_eq!(evaluation.group_count, 2);
    assert_eq!(evaluation.divergent_key_count, 1);
}

#[test]
fn u64_count_boundaries_are_rejected_when_not_recomputed() {
    let empty_forged = CrossNamespaceDivergenceReport {
        rows: Vec::new(),
        scanned_rows: u64::MAX,
        group_count: u64::MAX,
        divergent_key_count: u64::MAX,
    };
    assert!(!empty_forged.is_valid());
    assert!(!empty_forged.is_zero_divergence());

    let one_row_forged = CrossNamespaceDivergenceReport {
        rows: vec![row("WZ", "c", "x", "s", "d")],
        scanned_rows: 1,
        group_count: u64::MAX,
        divergent_key_count: 0,
    };
    assert!(!one_row_forged.is_valid());

    let one_row_zero_forged = CrossNamespaceDivergenceReport {
        rows: vec![row("WZ", "c", "x", "s", "d")],
        scanned_rows: 1,
        group_count: 1,
        divergent_key_count: u64::MAX,
    };
    assert!(!one_row_zero_forged.is_valid());
    assert!(!one_row_zero_forged.is_zero_divergence());
}
