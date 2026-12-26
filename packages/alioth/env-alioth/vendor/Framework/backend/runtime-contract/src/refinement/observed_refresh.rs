//! Pure-data observed refresh lifecycle certificate.
//!
//! Production explicit refresh records real observed events (`lock`, `beginTx`,
//! `refresh`, `commit`, `unlock result`, `close`) together with the session lock
//! lane and database snapshot identity. `is_valid` replays the same small state
//! machine as `Alioth.ObservedRefreshCertificate.valid` and fails closed on
//! skipped steps, publication before commit, unlock failure without close, wrong
//! lanes, or mismatched snapshot identity. It does not prove PostgreSQL internals
//! or arbitrary Rust execution paths.

use super::production::SnapshotIdentityCertificate;

/// Session advisory-lock lane for one observed refresh lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockKind {
    Plan,
    Title,
}

/// Observed result of attempting `pg_advisory_unlock` for a session lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnlockResult {
    Ok,
    ReturnedFalse,
    Error,
}

/// Transaction phase in the certificate replay machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxPhase {
    Idle,
    Open,
    Committed,
}

/// One observed refresh lifecycle event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservedRefreshEvent {
    Lock(LockKind),
    BeginTx(LockKind),
    Refresh,
    Commit,
    Unlock {
        lane: LockKind,
        result: UnlockResult,
    },
    Close,
}

/// Observed refresh certificate: lane, observed before/after snapshot identity,
/// and the real event sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedRefreshCertificate {
    pub lane: LockKind,
    pub snapshot: SnapshotIdentityCertificate,
    pub events: Vec<ObservedRefreshEvent>,
}

impl ObservedRefreshCertificate {
    pub fn new(
        lane: LockKind,
        snapshot: SnapshotIdentityCertificate,
        events: Vec<ObservedRefreshEvent>,
    ) -> Self {
        Self {
            lane,
            snapshot,
            events,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.snapshot.is_valid()
            && match RefreshReplayState::initial().run(self, &self.events) {
                Some(state) => self.finished(&state),
                None => false,
            }
    }

    fn finished(&self, state: &RefreshReplayState) -> bool {
        state.unlock_seen
            && !state.requires_close
            && !state.lock_held(LockKind::Plan)
            && !state.lock_held(LockKind::Title)
            && state.settled()
            && state.published.as_deref() == Some(self.snapshot.after.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RefreshReplayState {
    tx: TxPhase,
    tx_lane: Option<LockKind>,
    snapshot: Option<String>,
    staged: Option<String>,
    published: Option<String>,
    plan_locked: bool,
    title_locked: bool,
    connected: bool,
    requires_close: bool,
    unlock_seen: bool,
}

impl RefreshReplayState {
    fn initial() -> Self {
        Self {
            tx: TxPhase::Idle,
            tx_lane: None,
            snapshot: None,
            staged: None,
            published: None,
            plan_locked: false,
            title_locked: false,
            connected: true,
            requires_close: false,
            unlock_seen: false,
        }
    }

    fn lock_held(&self, lane: LockKind) -> bool {
        match lane {
            LockKind::Plan => self.plan_locked,
            LockKind::Title => self.title_locked,
        }
    }

    fn set_lock(&mut self, lane: LockKind, held: bool) {
        match lane {
            LockKind::Plan => self.plan_locked = held,
            LockKind::Title => self.title_locked = held,
        }
    }

    fn lane_locked(&self) -> bool {
        match self.tx_lane {
            Some(lane) => self.lock_held(lane),
            None => false,
        }
    }

    fn settled(&self) -> bool {
        match self.tx {
            TxPhase::Committed => self.connected,
            TxPhase::Idle => !self.connected,
            TxPhase::Open => false,
        }
    }

    fn step(
        &self,
        cert: &ObservedRefreshCertificate,
        event: &ObservedRefreshEvent,
    ) -> Option<Self> {
        match event {
            ObservedRefreshEvent::Lock(lane) => {
                if *lane == cert.lane
                    && self.tx == TxPhase::Idle
                    && self.connected
                    && !self.requires_close
                    && !self.lock_held(*lane)
                {
                    let mut next = self.clone();
                    next.set_lock(*lane, true);
                    Some(next)
                } else {
                    None
                }
            }
            ObservedRefreshEvent::BeginTx(lane) => {
                if *lane == cert.lane
                    && self.tx == TxPhase::Idle
                    && self.connected
                    && !self.requires_close
                    && self.lock_held(*lane)
                {
                    let mut next = self.clone();
                    next.tx = TxPhase::Open;
                    next.tx_lane = Some(*lane);
                    next.snapshot = Some(cert.snapshot.before.clone());
                    next.staged = None;
                    Some(next)
                } else {
                    None
                }
            }
            ObservedRefreshEvent::Refresh => {
                if self.tx == TxPhase::Open
                    && self.connected
                    && !self.requires_close
                    && self.lane_locked()
                {
                    let snap = self.snapshot.clone()?;
                    let mut next = self.clone();
                    next.staged = Some(snap);
                    Some(next)
                } else {
                    None
                }
            }
            ObservedRefreshEvent::Commit => {
                if self.tx == TxPhase::Open
                    && self.connected
                    && !self.requires_close
                    && self.lane_locked()
                {
                    let snap = self.staged.clone()?;
                    let mut next = self.clone();
                    next.published = Some(snap);
                    next.tx = TxPhase::Committed;
                    next.staged = None;
                    Some(next)
                } else {
                    None
                }
            }
            ObservedRefreshEvent::Unlock { lane, result } => {
                if *lane == cert.lane
                    && self.tx == TxPhase::Committed
                    && self.connected
                    && !self.requires_close
                    && self.tx_lane == Some(*lane)
                {
                    match (result, self.lock_held(*lane)) {
                        (UnlockResult::Ok, true) => {
                            let mut next = self.clone();
                            next.set_lock(*lane, false);
                            next.unlock_seen = true;
                            Some(next)
                        }
                        (UnlockResult::Ok, false) => None,
                        (UnlockResult::ReturnedFalse, _) | (UnlockResult::Error, _) => {
                            let mut next = self.clone();
                            next.requires_close = true;
                            next.unlock_seen = true;
                            Some(next)
                        }
                    }
                } else {
                    None
                }
            }
            ObservedRefreshEvent::Close => {
                if self.connected {
                    let mut next = self.clone();
                    next.connected = false;
                    next.plan_locked = false;
                    next.title_locked = false;
                    next.tx = TxPhase::Idle;
                    next.tx_lane = None;
                    next.snapshot = None;
                    next.staged = None;
                    next.requires_close = false;
                    Some(next)
                } else {
                    None
                }
            }
        }
    }

    fn run(
        &self,
        cert: &ObservedRefreshCertificate,
        events: &[ObservedRefreshEvent],
    ) -> Option<Self> {
        let mut state = self.clone();
        for event in events {
            state = state.step(cert, event)?;
        }
        Some(state)
    }
}
