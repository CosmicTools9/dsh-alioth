//! Namespace-local Field binding replay/conflict certificate.
//!
//! Equality is over the stored protocol representation: normalized credential,
//! resolved coordinates, lifecycle source and canonical fact digest. Mutable
//! state and the raw fact body are deliberately absent.

/// Frozen Field binding components used by first-bind replay detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldBinding<Namespace, Coordinates, Credential, Source, Digest> {
    pub namespace: Namespace,
    pub coordinates: Coordinates,
    pub credential: Credential,
    pub fact_source: Source,
    pub fact_digest: Digest,
}

/// Pure comparison result for two candidate bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldBindingCertificate {
    same_scope: bool,
    exact_replay: bool,
}

impl FieldBindingCertificate {
    pub fn new<Namespace, Coordinates, Credential, Source, Digest>(
        existing: &FieldBinding<Namespace, Coordinates, Credential, Source, Digest>,
        candidate: &FieldBinding<Namespace, Coordinates, Credential, Source, Digest>,
    ) -> Self
    where
        Namespace: Eq,
        Coordinates: Eq,
        Credential: Eq,
        Source: Eq,
        Digest: Eq,
    {
        let same_scope = existing.namespace == candidate.namespace
            && existing.credential == candidate.credential;
        let exact_replay = same_scope
            && existing.coordinates == candidate.coordinates
            && existing.fact_source == candidate.fact_source
            && existing.fact_digest == candidate.fact_digest;
        Self {
            same_scope,
            exact_replay,
        }
    }

    /// The complete frozen binding is equal in the same namespace-local scope.
    pub fn valid(&self) -> bool {
        self.exact_replay
    }

    pub fn exact_replay(&self) -> bool {
        self.exact_replay
    }

    /// Same scoped credential but a different frozen binding.
    pub fn conflict(&self) -> bool {
        self.same_scope && !self.exact_replay
    }
}
