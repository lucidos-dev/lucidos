use super::*;

const REQUESTED: i64 = 1_000_000;
const DEADLINE: i64 = REQUESTED + 180_000;
const TOKEN: &str = "start-token";

fn record() -> RestartRecord {
    RestartRecord {
        restart_id: "r1".into(),
        requested_at_ms: REQUESTED,
        deadline_ms: DEADLINE,
        ..RestartRecord::default()
    }
}

fn with_watcher(pid: u32) -> RestartRecord {
    RestartRecord {
        watcher_pid: Some(pid),
        watcher_started_at: Some(TOKEN.into()),
        ..record()
    }
}

fn obs(leader: LeaderState) -> Observation {
    Observation {
        leader,
        stop_id: "41@5000".into(),
        ..Observation::default()
    }
}

fn first_build(pid: u32, ok: bool, build_id: &str) -> Option<FirstBuild> {
    Some(FirstBuild {
        pid,
        ok,
        build_id: Some(build_id.into()),
    })
}

fn settled(step: Step) -> Outcome {
    match step {
        Step::Settle(outcome) => outcome,
        other => panic!("expected a settle, got {other:?}"),
    }
}

const SOON: i64 = REQUESTED + 1_000;
const LATER: i64 = REQUESTED + NO_WATCHER_GRACE_MS;

#[test]
fn a_recorded_watcher_that_no_longer_matches_settles_as_exited() {
    let mut seen = obs(LeaderState::Gone);
    seen.watcher = WatcherMatch::Exited;
    let outcome = settled(decide(&with_watcher(7), &seen, SOON));
    assert_eq!(outcome.kind, OutcomeKind::RestartFailed);
    assert_eq!(outcome.reason.as_deref(), Some(reason::WATCHER_EXITED));
    assert_eq!(outcome.leader_state.as_deref(), Some("gone"));
    assert_eq!(outcome.stop_id.as_deref(), Some("41@5000"));
}

#[test]
fn a_recorded_watcher_waits_for_its_own_first_build() {
    let mut seen = obs(LeaderState::Alive);
    seen.watcher = WatcherMatch::Matches;
    assert_eq!(decide(&with_watcher(7), &seen, SOON), Step::Wait);
    seen.first_build = first_build(8, true, "8-1");
    assert_eq!(decide(&with_watcher(7), &seen, SOON), Step::Wait);
}

#[test]
fn a_failed_first_build_settles_with_the_watcher_token() {
    let mut seen = obs(LeaderState::Alive);
    seen.watcher = WatcherMatch::Matches;
    seen.first_build = first_build(7, false, "7-1");
    let outcome = settled(decide(&with_watcher(7), &seen, SOON));
    assert_eq!(outcome.kind, OutcomeKind::FirstBuildFailed);
    assert_eq!(outcome.watcher_token.as_deref(), Some(TOKEN));
}

#[test]
fn a_green_first_build_settles_once_it_is_served() {
    let mut seen = obs(LeaderState::Alive);
    seen.watcher = WatcherMatch::Matches;
    seen.first_build = first_build(7, true, "7-1");
    seen.published = Some("7-0".into());
    seen.dist_servable = true;
    assert_eq!(decide(&with_watcher(7), &seen, SOON), Step::Wait);

    seen.published = Some("7-1".into());
    let outcome = settled(decide(&with_watcher(7), &seen, SOON));
    assert_eq!(outcome.kind, OutcomeKind::Running);
    assert_eq!(outcome.watcher_token.as_deref(), Some(TOKEN));

    seen.published = Some("7-2".into());
    seen.readiness = Readiness::Ready;
    assert_eq!(
        settled(decide(&with_watcher(7), &seen, SOON)).kind,
        OutcomeKind::Running
    );
}

#[test]
fn a_green_first_build_waits_while_dist_cannot_be_served() {
    let mut seen = obs(LeaderState::Alive);
    seen.watcher = WatcherMatch::Matches;
    seen.first_build = first_build(7, true, "7-1");
    seen.published = Some("7-1".into());
    assert_eq!(decide(&with_watcher(7), &seen, SOON), Step::Wait);
}

#[test]
fn a_reused_watcher_settles_by_the_readiness_rule() {
    let reused = RestartRecord {
        reused_pid: Some(9),
        ..record()
    };
    let mut seen = obs(LeaderState::Alive);
    seen.leader_pid = Some(9);
    seen.leader_token = Some("reused-token".into());
    assert_eq!(decide(&reused, &seen, SOON), Step::Wait);

    seen.readiness = Readiness::Ready;
    let outcome = settled(decide(&reused, &seen, SOON));
    assert_eq!(outcome.kind, OutcomeKind::Running);
    assert_eq!(outcome.watcher_token.as_deref(), Some("reused-token"));

    seen.readiness = Readiness::ReadyFailed;
    assert_eq!(
        settled(decide(&reused, &seen, SOON)).kind,
        OutcomeKind::FirstBuildFailed
    );
}

#[test]
fn a_reused_watcher_that_stopped_leading_settles_as_exited() {
    let reused = RestartRecord {
        reused_pid: Some(9),
        ..record()
    };
    let mut seen = obs(LeaderState::Alive);
    seen.leader_pid = Some(10);
    assert_eq!(
        settled(decide(&reused, &seen, SOON)).reason.as_deref(),
        Some(reason::WATCHER_EXITED)
    );
    seen.leader = LeaderState::Orphaned;
    seen.leader_pid = Some(9);
    assert_eq!(
        settled(decide(&reused, &seen, SOON)).reason.as_deref(),
        Some(reason::WATCHER_EXITED)
    );
}

#[test]
fn a_start_that_died_before_its_watcher_settles_after_the_grace() {
    assert_eq!(decide(&record(), &obs(LeaderState::Gone), SOON), Step::Wait);
    let cases = [
        (LeaderState::HeldOutside, Some(reason::HELD_OUTSIDE)),
        (LeaderState::Gone, Some(reason::WATCHER_EXITED)),
        (LeaderState::Orphaned, Some(reason::WATCHER_EXITED)),
    ];
    for (leader, expected) in cases {
        let outcome = settled(decide(&record(), &obs(leader), LATER));
        assert_eq!(outcome.reason.as_deref(), expected, "{leader:?}");
    }
    for leader in [
        LeaderState::Alive,
        LeaderState::Legacy,
        LeaderState::Unknown,
    ] {
        assert_eq!(
            decide(&record(), &obs(leader), LATER),
            Step::Wait,
            "{leader:?}"
        );
    }
}

#[test]
fn a_start_that_died_after_the_deadline_claims_the_timeout() {
    assert_eq!(
        decide(&record(), &obs(LeaderState::Gone), DEADLINE),
        Step::ClaimTimeout
    );
    let mut seen = obs(LeaderState::Alive);
    seen.watcher = WatcherMatch::Matches;
    assert_eq!(
        decide(&with_watcher(7), &seen, DEADLINE),
        Step::ClaimTimeout
    );
}

#[test]
fn a_watcher_probe_that_could_not_answer_waits() {
    let mut seen = obs(LeaderState::Alive);
    seen.first_build = first_build(7, true, "7-1");
    assert_eq!(seen.watcher, WatcherMatch::Unknown);
    assert_eq!(decide(&with_watcher(7), &seen, SOON), Step::Wait);
}

#[test]
fn a_failed_probe_reads_as_an_exit_only_when_the_state_proves_it() {
    let read =
        |probe, leader, pid_file| WatcherMatch::from_probe(probe, TOKEN, 7, leader, pid_file);
    assert_eq!(
        read(Some(TOKEN), LeaderState::Alive, Some(7)),
        WatcherMatch::Matches
    );
    assert_eq!(
        read(Some("later"), LeaderState::Alive, Some(7)),
        WatcherMatch::Exited
    );
    assert_eq!(read(None, LeaderState::Gone, Some(7)), WatcherMatch::Exited);
    assert_eq!(
        read(None, LeaderState::Orphaned, Some(7)),
        WatcherMatch::Exited
    );
    assert_eq!(
        read(None, LeaderState::Alive, Some(7)),
        WatcherMatch::Unknown
    );
    assert_eq!(
        read(None, LeaderState::Unknown, Some(7)),
        WatcherMatch::Unknown
    );
    assert_eq!(
        read(None, LeaderState::Gone, Some(8)),
        WatcherMatch::Unknown
    );
    assert_eq!(read(None, LeaderState::Gone, None), WatcherMatch::Unknown);
}

#[test]
fn a_build_that_finished_before_the_timeout_claim_settles_past_the_deadline() {
    let mut seen = obs(LeaderState::Alive);
    seen.watcher = WatcherMatch::Matches;
    seen.first_build = first_build(7, true, "7-1");
    seen.published = Some("7-1".into());
    seen.dist_servable = true;
    assert_eq!(
        settled(decide(&with_watcher(7), &seen, DEADLINE + 5_000)).kind,
        OutcomeKind::Running
    );
    seen.first_build = first_build(7, false, "7-1");
    assert_eq!(
        settled(decide(&with_watcher(7), &seen, DEADLINE + 5_000)).kind,
        OutcomeKind::FirstBuildFailed
    );

    let reused = RestartRecord {
        reused_pid: Some(9),
        ..record()
    };
    let mut seen = obs(LeaderState::Alive);
    seen.leader_pid = Some(9);
    seen.readiness = Readiness::ReadyFailed;
    assert_eq!(
        settled(decide(&reused, &seen, DEADLINE)).kind,
        OutcomeKind::FirstBuildFailed
    );
}

#[test]
fn an_exit_seen_past_the_deadline_still_claims_the_timeout() {
    let mut seen = obs(LeaderState::Gone);
    seen.watcher = WatcherMatch::Exited;
    assert_eq!(
        decide(&with_watcher(7), &seen, DEADLINE),
        Step::ClaimTimeout
    );
}

#[test]
fn a_fresh_timeout_claim_waits_and_a_stale_one_is_taken_over() {
    let claimed = RestartRecord {
        timing_out: Some(TimingOut {
            claimed_at_ms: DEADLINE,
        }),
        ..with_watcher(7)
    };
    let seen = obs(LeaderState::Alive);
    assert_eq!(decide(&claimed, &seen, DEADLINE + 1_000), Step::Wait);
    assert_eq!(
        decide(&claimed, &seen, DEADLINE + STALE_TIMEOUT_CLAIM_MS),
        Step::ClaimTimeout
    );
}

#[test]
fn a_timeout_names_a_lock_that_the_stop_could_not_free() {
    let seen = obs(LeaderState::HeldOutside);
    assert_eq!(
        timed_out(true, &seen, DEADLINE).reason.as_deref(),
        Some(reason::LOCK_STILL_HELD)
    );
    let outcome = timed_out(false, &seen, DEADLINE);
    assert_eq!(outcome.reason.as_deref(), Some(reason::TIMED_OUT));
    assert_eq!(outcome.leader_state.as_deref(), Some("held_outside"));
}

fn settle(record: RestartRecord, outcome: Outcome) -> RestartRecord {
    RestartRecord {
        outcome: Some(outcome),
        ..record
    }
}

#[test]
fn with_no_record_the_live_leader_decides() {
    for (leader, expected) in [
        (LeaderState::Alive, Derived::Running),
        (LeaderState::Legacy, Derived::Running),
        (LeaderState::Unknown, Derived::Running),
        (LeaderState::Gone, Derived::Stopped),
        (LeaderState::Orphaned, Derived::Stopped),
        (LeaderState::HeldOutside, Derived::Stopped),
    ] {
        assert_eq!(derive(None, &obs(leader)), expected, "{leader:?}");
    }
}

#[test]
fn an_unsettled_restart_outranks_the_live_leader() {
    assert_eq!(
        derive(Some(&record()), &obs(LeaderState::Gone)),
        Derived::Restarting {
            restart_id: "r1".into(),
            deadline_ms: DEADLINE,
        }
    );
}

#[test]
fn a_failed_first_build_shows_while_its_watcher_leads_and_builds_nothing_green() {
    let failed = settle(
        with_watcher(7),
        built(OutcomeKind::FirstBuildFailed, Some(TOKEN.into()), SOON),
    );
    let mut seen = obs(LeaderState::Alive);
    seen.leader_token = Some(TOKEN.into());
    assert_eq!(
        derive(Some(&failed), &seen),
        Derived::FirstBuildFailed {
            restart_id: "r1".into()
        }
    );

    seen.readiness = Readiness::Ready;
    assert_eq!(derive(Some(&failed), &seen), Derived::Running);

    seen.readiness = Readiness::ReadyFailed;
    seen.leader_token = Some("another-token".into());
    assert_eq!(derive(Some(&failed), &seen), Derived::Running);
}

#[test]
fn a_failed_first_build_whose_watcher_died_reads_as_a_new_stop() {
    let failed = settle(
        with_watcher(7),
        built(OutcomeKind::FirstBuildFailed, Some(TOKEN.into()), SOON),
    );
    assert_eq!(
        derive(Some(&failed), &obs(LeaderState::Gone)),
        Derived::Stopped
    );
}

#[test]
fn a_running_outcome_defers_to_the_live_leader() {
    let running = settle(
        with_watcher(7),
        built(OutcomeKind::Running, Some(TOKEN.into()), SOON),
    );
    let mut seen = obs(LeaderState::Alive);
    seen.leader_token = Some(TOKEN.into());
    assert_eq!(derive(Some(&running), &seen), Derived::Running);
    assert_eq!(
        derive(Some(&running), &obs(LeaderState::Gone)),
        Derived::Stopped
    );
}

#[test]
fn a_failed_restart_holds_until_a_new_watcher_starts() {
    let seen = obs(LeaderState::Gone);
    let failed = settle(record(), failed(reason::WATCHER_EXITED, &seen, LATER));
    assert_eq!(
        derive(Some(&failed), &seen),
        Derived::RestartFailed {
            restart_id: "r1".into(),
            reason: reason::WATCHER_EXITED.into(),
        }
    );

    let mut restarted = obs(LeaderState::Alive);
    restarted.stop_id = "52@9000".into();
    assert_eq!(derive(Some(&failed), &restarted), Derived::Running);

    let mut died_again = obs(LeaderState::Gone);
    died_again.stop_id = "52@9000".into();
    assert_eq!(derive(Some(&failed), &died_again), Derived::Stopped);
}

#[test]
fn a_request_joins_the_unsettled_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (first, created) = request(dir.path(), "/ws/a", REQUESTED).unwrap();
    assert!(created);
    assert_eq!(first.deadline_ms, DEADLINE);

    let (joined, created) = request(dir.path(), "/ws/b", SOON).unwrap();
    assert!(!created);
    assert_eq!(joined, first);
    assert_eq!(
        read_record(dir.path()).unwrap().workspace.as_deref(),
        Some("/ws/a")
    );
}

#[test]
fn a_request_after_a_settled_restart_starts_a_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let (first, _) = request(dir.path(), "/ws/a", REQUESTED).unwrap();
    with_record(dir.path(), |record| {
        let current = record.as_mut().unwrap();
        current.outcome = Some(built(OutcomeKind::Running, None, SOON));
    })
    .unwrap();

    let (next, created) = request(dir.path(), "/ws/a", LATER).unwrap();
    assert!(created);
    assert_ne!(next.restart_id, first.restart_id);
    assert!(read_record(dir.path()).unwrap().unsettled());
}

#[test]
fn a_rewrite_keeps_keys_another_writer_added() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(RECORD_FILE),
        r#"{"restart_id":"r1","requested_at_ms":1,"deadline_ms":2,"watcher_pid":7,"script_note":{"by":"wrapper"}}"#,
    )
    .unwrap();
    with_record(dir.path(), |record| {
        record.as_mut().unwrap().outcome = Some(built(OutcomeKind::Running, None, 3));
    })
    .unwrap();

    let text = std::fs::read_to_string(dir.path().join(RECORD_FILE)).unwrap();
    let written: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(written["script_note"]["by"], "wrapper");
    assert_eq!(written["watcher_pid"], 7);
    assert_eq!(written["outcome"]["kind"], "running");
}

#[test]
fn an_unchanged_record_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let answer = with_record(dir.path(), |record| record.is_none()).unwrap();
    assert!(answer);
    assert!(!dir.path().join(RECORD_FILE).exists());
}

#[test]
fn the_stop_id_names_the_pid_file_by_pid_and_time() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(stop_id(dir.path()), "none");
    std::fs::write(dir.path().join("pid"), "4242\n").unwrap();
    let id = stop_id(dir.path());
    let (pid, at) = id.split_once('@').unwrap();
    assert_eq!(pid, "4242");
    assert!(at.parse::<u128>().unwrap() > 0);
    assert_eq!(stop_id(dir.path()), id);
}

#[test]
fn same_inputs_ignores_only_what_a_decision_does_not_read() {
    let seen = with_watcher(7);
    let mut moved = seen.clone();
    moved.workspace = Some("/ws/other".into());
    assert!(same_inputs(&seen, &moved));
    moved.reused_pid = Some(9);
    assert!(!same_inputs(&seen, &moved));
}
