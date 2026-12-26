use runtime_contract::refinement::{FieldBinding, FieldBindingCertificate};

#[test]
fn field_binding_certificate_separates_replay_conflict_and_namespace() {
    let existing = FieldBinding {
        namespace: "WZ",
        coordinates: (1, 2, 3),
        credential: ("entity", "data:warehouse/primary", 1),
        fact_source: "7",
        fact_digest: "abc",
    };
    let replay = FieldBinding { ..existing };
    let certificate = FieldBindingCertificate::new(&existing, &replay);
    assert!(certificate.valid());
    assert!(certificate.exact_replay());
    assert!(!certificate.conflict());

    let other_coordinates = FieldBinding {
        coordinates: (9, 2, 3),
        ..existing
    };
    assert!(FieldBindingCertificate::new(&existing, &other_coordinates).conflict());
    let other_source = FieldBinding {
        fact_source: "8",
        ..existing
    };
    assert!(FieldBindingCertificate::new(&existing, &other_source).conflict());
    let other_digest = FieldBinding {
        fact_digest: "def",
        ..existing
    };
    assert!(FieldBindingCertificate::new(&existing, &other_digest).conflict());

    let other_namespace = FieldBinding {
        namespace: "SE",
        fact_digest: "def",
        ..existing
    };
    let scoped = FieldBindingCertificate::new(&existing, &other_namespace);
    assert!(!scoped.exact_replay());
    assert!(!scoped.conflict());
}
