use runtime_contract::refinement::{
    LockKind, ObservedRefreshCertificate, ObservedRefreshEvent, SnapshotIdentityCertificate,
    UnlockResult,
};

fn snapshot(before: &str, after: &str) -> SnapshotIdentityCertificate {
    SnapshotIdentityCertificate::new(before.to_owned(), after.to_owned())
}

fn certificate(lane: LockKind, events: Vec<ObservedRefreshEvent>) -> ObservedRefreshCertificate {
    ObservedRefreshCertificate::new(lane, snapshot("snapshot-a", "snapshot-a"), events)
}

fn cycle(lane: LockKind, result: UnlockResult) -> Vec<ObservedRefreshEvent> {
    vec![
        ObservedRefreshEvent::Lock(lane),
        ObservedRefreshEvent::BeginTx(lane),
        ObservedRefreshEvent::Refresh,
        ObservedRefreshEvent::Commit,
        ObservedRefreshEvent::Unlock { lane, result },
    ]
}

#[test]
fn accepts_real_ok_failure_and_bootstrap_sequences() {
    for lane in [LockKind::Plan, LockKind::Title] {
        assert!(certificate(lane, cycle(lane, UnlockResult::Ok)).is_valid());
        let mut bootstrap = vec![
            ObservedRefreshEvent::Lock(lane),
            ObservedRefreshEvent::BeginTx(lane),
            ObservedRefreshEvent::Refresh,
            ObservedRefreshEvent::Refresh,
        ];
        bootstrap.push(ObservedRefreshEvent::Commit);
        bootstrap.push(ObservedRefreshEvent::Unlock {
            lane,
            result: UnlockResult::Ok,
        });
        assert!(certificate(lane, bootstrap).is_valid());
        assert!(certificate(
            lane,
            vec![
                ObservedRefreshEvent::Lock(lane),
                ObservedRefreshEvent::BeginTx(lane),
                ObservedRefreshEvent::Refresh,
                ObservedRefreshEvent::Commit,
                ObservedRefreshEvent::Unlock {
                    lane,
                    result: UnlockResult::ReturnedFalse,
                },
                ObservedRefreshEvent::Close,
            ],
        )
        .is_valid());
        assert!(certificate(
            lane,
            vec![
                ObservedRefreshEvent::Lock(lane),
                ObservedRefreshEvent::BeginTx(lane),
                ObservedRefreshEvent::Refresh,
                ObservedRefreshEvent::Commit,
                ObservedRefreshEvent::Unlock {
                    lane,
                    result: UnlockResult::Error,
                },
                ObservedRefreshEvent::Close,
            ],
        )
        .is_valid());
    }
}

#[test]
fn rejects_skipped_steps_and_uncommitted_publication() {
    let plan = LockKind::Plan;
    let lock = ObservedRefreshEvent::Lock(plan);
    let begin = ObservedRefreshEvent::BeginTx(plan);
    let refresh = ObservedRefreshEvent::Refresh;
    let commit = ObservedRefreshEvent::Commit;
    let unlock_ok = ObservedRefreshEvent::Unlock {
        lane: plan,
        result: UnlockResult::Ok,
    };
    let invalid = vec![
        vec![],
        vec![lock],
        vec![lock, begin],
        vec![lock, begin, refresh],
        vec![lock, begin, refresh, unlock_ok],
        vec![refresh, commit, unlock_ok],
        vec![lock, refresh, commit, unlock_ok],
        vec![lock, begin, commit, unlock_ok],
        vec![lock, begin, refresh, commit],
        vec![lock, begin, refresh, commit, commit, unlock_ok],
        vec![lock, lock, begin, refresh, commit, unlock_ok],
        vec![lock, begin, begin, refresh, commit, unlock_ok],
    ];
    for events in invalid {
        assert!(
            !certificate(plan, events.clone()).is_valid(),
            "forged sequence must fail closed: {events:?}"
        );
    }
}

#[test]
fn rejects_unlock_failure_without_close_and_wrong_lane() {
    for result in [UnlockResult::ReturnedFalse, UnlockResult::Error] {
        let mut events = cycle(LockKind::Plan, result);
        assert!(!certificate(LockKind::Plan, events.clone()).is_valid());
        events.push(ObservedRefreshEvent::Close);
        assert!(certificate(LockKind::Plan, events.clone()).is_valid());
        events.push(ObservedRefreshEvent::Refresh);
        assert!(!certificate(LockKind::Plan, events).is_valid());
    }

    let wrong_lane_cycle = vec![
        ObservedRefreshEvent::Lock(LockKind::Plan),
        ObservedRefreshEvent::BeginTx(LockKind::Title),
        ObservedRefreshEvent::Refresh,
        ObservedRefreshEvent::Commit,
        ObservedRefreshEvent::Unlock {
            lane: LockKind::Title,
            result: UnlockResult::Ok,
        },
    ];
    assert!(!certificate(LockKind::Plan, wrong_lane_cycle.clone()).is_valid());
    assert!(!certificate(LockKind::Title, wrong_lane_cycle).is_valid());

    let wrong_unlock_lane = vec![
        ObservedRefreshEvent::Lock(LockKind::Plan),
        ObservedRefreshEvent::BeginTx(LockKind::Plan),
        ObservedRefreshEvent::Refresh,
        ObservedRefreshEvent::Commit,
        ObservedRefreshEvent::Unlock {
            lane: LockKind::Title,
            result: UnlockResult::Ok,
        },
    ];
    assert!(!certificate(LockKind::Plan, wrong_unlock_lane).is_valid());
}

#[test]
fn rejects_snapshot_identity_drift_and_early_close() {
    let events = cycle(LockKind::Plan, UnlockResult::Ok);
    for snapshot in [
        snapshot("", "snapshot-a"),
        snapshot("snapshot-a", ""),
        snapshot("snapshot-a", "snapshot-b"),
        snapshot("", ""),
    ] {
        assert!(
            !ObservedRefreshCertificate::new(LockKind::Plan, snapshot, events.clone()).is_valid()
        );
    }

    let close_before_unlock = vec![
        ObservedRefreshEvent::Lock(LockKind::Plan),
        ObservedRefreshEvent::BeginTx(LockKind::Plan),
        ObservedRefreshEvent::Refresh,
        ObservedRefreshEvent::Commit,
        ObservedRefreshEvent::Close,
    ];
    assert!(!certificate(LockKind::Plan, close_before_unlock).is_valid());

    let unlock_false_then_close_then_extra = vec![
        ObservedRefreshEvent::Lock(LockKind::Plan),
        ObservedRefreshEvent::BeginTx(LockKind::Plan),
        ObservedRefreshEvent::Refresh,
        ObservedRefreshEvent::Commit,
        ObservedRefreshEvent::Unlock {
            lane: LockKind::Plan,
            result: UnlockResult::ReturnedFalse,
        },
        ObservedRefreshEvent::Close,
        ObservedRefreshEvent::Unlock {
            lane: LockKind::Plan,
            result: UnlockResult::Ok,
        },
    ];
    assert!(!certificate(LockKind::Plan, unlock_false_then_close_then_extra).is_valid());
}
