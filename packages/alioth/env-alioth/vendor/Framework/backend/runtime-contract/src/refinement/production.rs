/// Abstract production snapshot state: source token, published MV token, lock
/// flag, and the active snapshot fixed by `Acquire`. Tokens carry no order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotState<V> {
    pub source: V,
    pub mv: V,
    pub locked: bool,
    pub active: Option<V>,
}

/// Production snapshot transition: write a new source token, acquire the
/// snapshot lock, or publish the active snapshot and release the lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotStep<V> {
    Write(V),
    Acquire,
    Publish,
}

/// Proof-carrying execution certificate: initial state, steps, and final state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotExecutionCertificate<V> {
    pub initial: SnapshotState<V>,
    pub steps: Vec<SnapshotStep<V>>,
    pub r#final: SnapshotState<V>,
}

impl<V: Clone + Eq> SnapshotState<V> {
    pub fn unlocked(source: V, mv: V) -> Self {
        Self {
            source,
            mv,
            locked: false,
            active: None,
        }
    }

    pub fn invariant(&self) -> bool {
        self.locked == self.active.is_some()
            && self.active.as_ref().is_none_or(|snap| snap == &self.source)
    }

    pub fn step(&self, step: &SnapshotStep<V>) -> Option<Self> {
        match step {
            SnapshotStep::Write(next) => {
                if self.locked {
                    None
                } else {
                    let mut state = self.clone();
                    state.source = next.clone();
                    Some(state)
                }
            }
            SnapshotStep::Acquire => {
                if self.locked {
                    None
                } else {
                    let mut state = self.clone();
                    state.locked = true;
                    state.active = Some(state.source.clone());
                    Some(state)
                }
            }
            SnapshotStep::Publish => {
                if !self.locked {
                    return None;
                }
                let snap = self.active.as_ref()?.clone();
                let mut state = self.clone();
                state.mv = snap;
                state.locked = false;
                state.active = None;
                Some(state)
            }
        }
    }

    pub fn run(&self, steps: &[SnapshotStep<V>]) -> Option<Self> {
        let mut state = self.clone();
        for step in steps {
            state = state.step(step)?;
        }
        Some(state)
    }
}

/// Equality certificate for PostgreSQL transaction snapshot identifiers observed
/// before and after a refined refresh. It carries no content-digest semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotIdentityCertificate {
    pub before: String,
    pub after: String,
}

impl SnapshotIdentityCertificate {
    pub fn new(before: String, after: String) -> Self {
        Self { before, after }
    }

    pub fn is_valid(&self) -> bool {
        !self.before.is_empty() && !self.after.is_empty() && self.before == self.after
    }
}

impl<V: Clone + Eq> SnapshotExecutionCertificate<V> {
    pub fn new(
        initial: SnapshotState<V>,
        steps: Vec<SnapshotStep<V>>,
        r#final: SnapshotState<V>,
    ) -> Self {
        Self {
            initial,
            steps,
            r#final,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.initial.invariant() && self.initial.run(&self.steps).as_ref() == Some(&self.r#final)
    }
}
