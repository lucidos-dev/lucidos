use super::*;

fn beat(version: &str, blocker: Option<&str>) -> Heartbeat {
    Heartbeat {
        version: version.to_string(),
        blocker: blocker.map(str::to_string),
        progress: None,
        active_request: ActiveRequest::Omitted,
    }
}

fn beat_with(id: &str, frame: Value) -> Heartbeat {
    Heartbeat {
        progress: Some(RelayedProgress {
            request: id.to_string(),
            frame,
        }),
        ..beat("1.0.0", None)
    }
}

fn claim(relay: &UpdateRelay, now: Instant) -> Ticket {
    let ticket = relay.request(Some("1.1.0"), now, None).unwrap();
    assert_eq!(
        relay.heartbeat(beat("1.0.0", None), now),
        Some(ticket.clone())
    );
    ticket
}

fn beat_active(id: Option<&str>) -> Heartbeat {
    serde_json::from_value(json!({ "version": "1.0.0", "active_request": id })).unwrap()
}

fn attached(now: Instant) -> UpdateRelay {
    let relay = UpdateRelay::default();
    assert_eq!(relay.heartbeat(beat("1.0.0", None), now), None);
    relay
}

#[test]
fn a_fresh_gateway_reports_no_client_and_no_relay() {
    let relay = UpdateRelay::default();
    assert_eq!(
        relay.snapshot(Instant::now()),
        json!({ "client": null, "request": null })
    );
}

#[test]
fn a_request_with_no_client_is_refused() {
    let relay = UpdateRelay::default();
    assert_eq!(
        relay.request(Some("1.1.0"), Instant::now(), None),
        Err(Refusal::NoClient)
    );
}

#[test]
fn a_client_that_stopped_beating_is_not_attached() {
    let t0 = Instant::now();
    let relay = attached(t0);
    let later = t0 + ATTACHED_WITHIN;
    assert_eq!(relay.snapshot(later)["client"], Value::Null);
    assert_eq!(
        relay.request(Some("1.1.0"), later, None),
        Err(Refusal::NoClient)
    );
}

#[test]
fn a_blocked_client_refuses_with_its_own_reason() {
    let now = Instant::now();
    let relay = UpdateRelay::default();
    relay.heartbeat(beat("1.0.0", Some("needs an admin password")), now);
    assert_eq!(
        relay.request(Some("1.1.0"), now, None),
        Err(Refusal::Blocked("needs an admin password".to_string()))
    );
    assert_eq!(
        relay.snapshot(now)["client"]["blocker"],
        "needs an admin password"
    );
}

#[test]
fn a_request_needs_a_release_newer_than_the_client() {
    let now = Instant::now();
    let relay = attached(now);
    for latest in [None, Some("1.0.0"), Some("0.9.9")] {
        assert_eq!(
            relay.request(latest, now, None),
            Err(Refusal::NoNewerRelease),
            "{latest:?}"
        );
    }
}

#[test]
fn a_request_is_handed_to_exactly_one_heartbeat() {
    let now = Instant::now();
    let relay = attached(now);
    let ticket = relay.request(Some("1.1.0"), now, None).unwrap();
    assert_eq!(ticket.version, "1.1.0");
    assert!(relay.snapshot(now)["request"]
        .get("client_request_id")
        .is_none());
    assert_eq!(relay.snapshot(now)["request"]["state"], "requested");

    assert_eq!(
        relay.heartbeat(beat("1.0.0", None), now),
        Some(ticket.clone())
    );
    assert_eq!(relay.heartbeat(beat("1.0.0", None), now), None);
    assert_eq!(relay.snapshot(now)["request"]["state"], "running");
}

#[test]
fn an_unclaimed_request_expires_and_is_never_handed_out() {
    let t0 = Instant::now();
    let relay = attached(t0);
    relay.request(Some("1.1.0"), t0, None).unwrap();
    let later = t0 + REQUEST_EXPIRES_AFTER;
    assert_eq!(relay.heartbeat(beat("1.0.0", None), later), None);
    assert_eq!(relay.snapshot(later)["request"], Value::Null);
}

#[test]
fn a_second_request_is_refused_while_one_is_pending_or_running() {
    let now = Instant::now();
    let relay = attached(now);
    relay.request(Some("1.1.0"), now, None).unwrap();
    assert_eq!(
        relay.request(Some("1.1.0"), now, None),
        Err(Refusal::InFlight),
        "pending"
    );
    relay.heartbeat(beat("1.0.0", None), now);
    assert_eq!(
        relay.request(Some("1.1.0"), now, None),
        Err(Refusal::InFlight),
        "running"
    );
}

#[test]
fn progress_reaches_the_snapshot_unchanged() {
    let now = Instant::now();
    let relay = attached(now);
    let ticket = claim(&relay, now);
    let frame = json!({ "version": "1.1.0", "phase": "downloading", "downloaded": 5, "total": 10 });
    relay.heartbeat(beat_with(&ticket.id, frame.clone()), now);
    let snap = relay.snapshot(now);
    assert_eq!(snap["request"]["id"], ticket.id.as_str());
    assert_eq!(snap["request"]["state"], "running");
    assert_eq!(snap["request"]["progress"], frame);
}

#[test]
fn a_terminal_frame_ends_the_run_and_frees_the_slot() {
    let now = Instant::now();
    let relay = attached(now);
    let ticket = claim(&relay, now);
    let frame = json!({
        "version": "1.1.0",
        "phase": "bundle-swap-failed",
        "message": "Reinstall Lucidos from the .dmg to recover."
    });
    relay.heartbeat(beat_with(&ticket.id, frame.clone()), now);
    let snap = relay.snapshot(now);
    assert_eq!(snap["request"]["state"], "ended");
    assert_eq!(snap["request"]["progress"], frame);
    assert!(relay.request(Some("1.1.0"), now, None).is_ok());
}

#[test]
fn a_frame_for_another_request_is_ignored() {
    let now = Instant::now();
    let relay = attached(now);
    claim(&relay, now);
    relay.heartbeat(
        beat_with("stale-1", json!({ "phase": "failed", "message": "old" })),
        now,
    );
    assert_eq!(relay.snapshot(now)["request"]["state"], "running");
}

#[test]
fn a_confirmed_run_survives_an_attachment_gap() {
    let t0 = Instant::now();
    let relay = attached(t0);
    let ticket = claim(&relay, t0);
    let frame = json!({ "phase": "installing" });
    relay.heartbeat(beat_with(&ticket.id, frame.clone()), t0);

    let snap = relay.snapshot(t0 + ATTACHED_WITHIN);
    assert_eq!(snap["client"], Value::Null);
    assert_eq!(snap["request"]["id"], ticket.id);
    assert_eq!(snap["request"]["progress"], frame);
}

#[test]
fn ticket_ids_never_repeat() {
    let now = Instant::now();
    let relay = attached(now);
    let first = claim(&relay, now);
    relay.heartbeat(beat_with(&first.id, json!({ "phase": "cancelled" })), now);
    let second = relay.request(Some("1.1.0"), now, None).unwrap();
    assert_ne!(first.id, second.id);
}

#[test]
fn an_old_boots_frames_cannot_finish_the_new_boots_first_ticket() {
    let now = Instant::now();
    let old_relay = UpdateRelay {
        boot: 1,
        ..UpdateRelay::default()
    };
    old_relay.heartbeat(beat("1.0.0", None), now);
    let old_ticket = old_relay.request(Some("1.1.0"), now, None).unwrap();

    let relay = UpdateRelay {
        boot: 2,
        ..UpdateRelay::default()
    };
    relay.heartbeat(beat("1.0.0", None), now);
    claim(&relay, now);
    relay.heartbeat(
        beat_with(&old_ticket.id, json!({ "phase": "cancelled" })),
        now,
    );
    assert_eq!(relay.snapshot(now)["request"]["state"], "running");
    assert_eq!(relay.snapshot(now)["request"]["progress"], Value::Null);
}

#[test]
fn the_relay_never_runs_a_process() {
    let source = include_str!("update_relay.rs");
    for forbidden in ["Command::new", "std::process", "tokio::process"] {
        assert!(
            !source.contains(forbidden),
            "the relay must not run processes, found {forbidden}"
        );
    }
}

#[test]
fn a_claim_the_client_never_confirms_is_dropped() {
    let t0 = Instant::now();
    let relay = attached(t0);
    claim(&relay, t0);
    let later = t0 + CLAIM_UNCONFIRMED_AFTER;
    let just_before = later - Duration::from_millis(1);
    relay.heartbeat(beat("1.0.0", None), just_before);
    assert_eq!(relay.snapshot(just_before)["request"]["state"], "running");
    assert_eq!(relay.snapshot(later)["request"], Value::Null);
    assert!(relay.request(Some("1.1.0"), later, None).is_ok());
}

#[test]
fn matching_active_request_confirms_and_refreshes_without_progress() {
    let t0 = Instant::now();
    let relay = attached(t0);
    let ticket = claim(&relay, t0);
    relay.heartbeat(beat_active(Some(&ticket.id)), t0);
    let later = t0 + CLAIM_UNCONFIRMED_AFTER;
    relay.heartbeat(beat_active(Some(&ticket.id)), later);
    let original_expiry = t0 + RUNNING_SILENCE_TIMEOUT;
    assert_eq!(relay.snapshot(original_expiry)["request"]["id"], ticket.id);
    assert_eq!(
        relay.snapshot(later + RUNNING_SILENCE_TIMEOUT)["request"],
        Value::Null
    );
}

#[test]
fn only_matching_progress_or_active_request_can_extend_a_run() {
    let t0 = Instant::now();
    let relay = attached(t0);
    let ticket = claim(&relay, t0);
    let frame = json!({ "phase": "downloading" });
    relay.heartbeat(beat_with(&ticket.id, frame.clone()), t0);
    let later = t0 + CLAIM_UNCONFIRMED_AFTER;
    relay.heartbeat(beat_with(&ticket.id, frame.clone()), later);
    let expires = later + RUNNING_SILENCE_TIMEOUT;
    let just_before = expires - Duration::from_millis(1);
    relay.heartbeat(
        serde_json::from_value(json!({ "version": "1.0.0" })).unwrap(),
        just_before,
    );
    relay.heartbeat(beat_active(Some("old-ticket")), just_before);
    relay.heartbeat(beat_with("old-ticket", frame), just_before);
    assert_eq!(relay.snapshot(just_before)["request"]["id"], ticket.id);
    assert_eq!(relay.snapshot(expires)["request"], Value::Null);
}

#[test]
fn a_committed_run_expires_only_after_the_longer_silence_window() {
    for phase in COMMITTED_PHASES {
        let t0 = Instant::now();
        let relay = attached(t0);
        let ticket = claim(&relay, t0);
        relay.heartbeat(beat_with(&ticket.id, json!({ "phase": phase })), t0);
        let expires = t0 + COMMITTED_RUN_TIMEOUT;
        assert_eq!(
            relay.snapshot(expires - Duration::from_millis(1))["request"]["id"],
            ticket.id
        );
        assert_eq!(relay.snapshot(expires)["request"], Value::Null);
    }
}

#[test]
fn a_reopened_idle_client_frees_the_slot_even_after_a_committed_frame() {
    let now = Instant::now();
    let relay = attached(now);
    let ticket = claim(&relay, now);
    relay.heartbeat(beat_with(&ticket.id, json!({ "phase": "installing" })), now);
    relay.heartbeat(beat_active(None), now);
    assert_eq!(relay.snapshot(now)["request"], Value::Null);
    assert!(relay.request(Some("1.1.0"), now, None).is_ok());
}

#[test]
fn a_late_matching_heartbeat_updates_or_ends_a_run_even_after_a_status_poll() {
    let t0 = Instant::now();
    let relay = attached(t0);
    let ticket = claim(&relay, t0);
    relay.heartbeat(beat_with(&ticket.id, json!({ "phase": "downloading" })), t0);

    let after_silence = t0 + RUNNING_SILENCE_TIMEOUT + Duration::from_secs(5);
    assert_eq!(relay.snapshot(after_silence)["request"], Value::Null);
    relay.heartbeat(
        beat_with(&ticket.id, json!({ "phase": "verifying" })),
        after_silence,
    );
    assert_eq!(relay.snapshot(after_silence)["request"]["state"], "running");
    assert_eq!(
        relay.snapshot(after_silence)["request"]["progress"]["phase"],
        "verifying"
    );

    let later_failure = after_silence + RUNNING_SILENCE_TIMEOUT + Duration::from_secs(5);
    assert_eq!(relay.snapshot(later_failure)["request"], Value::Null);
    relay.heartbeat(
        beat_with(
            &ticket.id,
            json!({ "phase": "failed", "message": "disk full" }),
        ),
        later_failure,
    );
    assert_eq!(relay.snapshot(later_failure)["request"]["state"], "ended");
    assert_eq!(
        relay.snapshot(later_failure)["request"]["progress"]["phase"],
        "failed"
    );
    assert_eq!(
        relay.snapshot(later_failure)["request"]["progress"]["message"],
        "disk full"
    );
}

#[test]
fn a_new_request_after_expiry_replaces_the_expired_ticket_and_ignores_its_late_frames() {
    let t0 = Instant::now();
    let relay = attached(t0);
    let old_ticket = claim(&relay, t0);
    relay.heartbeat(
        beat_with(&old_ticket.id, json!({ "phase": "downloading" })),
        t0,
    );

    let after_silence = t0 + RUNNING_SILENCE_TIMEOUT + Duration::from_secs(5);
    relay.heartbeat(beat("1.0.0", None), after_silence - Duration::from_secs(6));
    assert_eq!(relay.snapshot(after_silence)["request"], Value::Null);
    let new_ticket = relay.request(Some("1.1.0"), after_silence, None).unwrap();
    assert_ne!(new_ticket.id, old_ticket.id);
    relay.heartbeat(
        beat_with(
            &old_ticket.id,
            json!({ "phase": "failed", "message": "stale" }),
        ),
        after_silence,
    );
    let snap = relay.snapshot(after_silence);
    assert_eq!(snap["request"]["id"], new_ticket.id);
    assert_eq!(snap["request"]["state"], "running");
    assert_eq!(snap["request"]["progress"], Value::Null);
}

mod refreshing {
    use super::*;
    use crate::release_check::tests::{deployment_in, http_ok, origin_serving, Origin};
    use crate::release_check::POLL_INTERVAL;

    const NEWER: &str = r#"{"version":"99.0.0"}"#;
    const NOTHING_NEWER: &str = "{}";

    async fn check_against(dir: &std::path::Path, body: &str) -> (ReleaseCheck, Origin) {
        let origin = origin_serving(http_ok(body), Duration::ZERO).await;
        let check =
            ReleaseCheck::with_origin(&deployment_in(dir, true), &origin.url, POLL_INTERVAL);
        (check, origin)
    }

    #[tokio::test]
    async fn a_release_the_gateway_has_not_polled_yet_is_found_and_queued() {
        let dir = tempfile::tempdir().unwrap();
        let (check, origin) = check_against(dir.path(), NEWER).await;
        let now = Instant::now();
        let relay = attached(now);
        assert_eq!(check.latest_version(), None);

        let ticket = relay
            .request_refreshing(&check, now, Some("browser-1"))
            .await
            .unwrap();

        assert_eq!(ticket.version, "99.0.0");
        assert_eq!(
            serde_json::to_value(&ticket).unwrap()["client_request_id"],
            "browser-1"
        );
        assert_eq!(origin.requests(), 1);
        let after_poll = Instant::now();
        let requested = &relay.snapshot(after_poll)["request"];
        assert_eq!(requested["state"], "requested");
        assert_eq!(requested["client_request_id"], "browser-1");
        assert_eq!(
            relay.heartbeat(beat_active(None), after_poll),
            Some(ticket.clone())
        );
        let running = &relay.snapshot(after_poll)["request"];
        assert_eq!(running["state"], "running");
        assert_eq!(running["client_request_id"], "browser-1");
        relay.heartbeat(
            beat_with(&ticket.id, json!({ "phase": "failed" })),
            after_poll,
        );
        let ended = &relay.snapshot(after_poll)["request"];
        assert_eq!(ended["state"], "ended");
        assert_eq!(ended["client_request_id"], "browser-1");
    }

    #[tokio::test]
    async fn an_origin_naming_nothing_newer_still_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let (check, origin) = check_against(dir.path(), NOTHING_NEWER).await;
        let now = Instant::now();
        let relay = attached(now);

        let refused = relay.request_refreshing(&check, now, None).await;

        assert_eq!(refused, Err(Refusal::NoNewerRelease));
        assert_eq!(origin.requests(), 1);
        assert_eq!(relay.snapshot(now)["request"], Value::Null);
    }

    #[tokio::test]
    async fn a_failed_poll_says_so_instead_of_claiming_nothing_is_published() {
        let dir = tempfile::tempdir().unwrap();
        let down =
            "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        let origin = origin_serving(down.to_string(), Duration::ZERO).await;
        let check =
            ReleaseCheck::with_origin(&deployment_in(dir.path(), true), &origin.url, POLL_INTERVAL);
        let now = Instant::now();
        let relay = attached(now);

        let refused = relay.request_refreshing(&check, now, None).await;

        assert!(
            matches!(refused, Err(Refusal::CheckFailed(_))),
            "{refused:?}"
        );
        assert!(refused.unwrap_err().message().contains("503"));
    }

    #[tokio::test]
    async fn a_release_already_known_is_queued_without_a_poll() {
        let dir = tempfile::tempdir().unwrap();
        let (check, origin) = check_against(dir.path(), NEWER).await;
        check.refresh(false).await;
        let now = Instant::now();
        let relay = attached(now);

        assert!(relay.request_refreshing(&check, now, None).await.is_ok());
        assert_eq!(origin.requests(), 1);
    }

    #[tokio::test]
    async fn only_a_missing_newer_release_reaches_the_origin() {
        let dir = tempfile::tempdir().unwrap();
        let (check, origin) = check_against(dir.path(), NEWER).await;
        let now = Instant::now();

        let unattached = UpdateRelay::default();
        assert_eq!(
            unattached.request_refreshing(&check, now, None).await,
            Err(Refusal::NoClient)
        );

        let blocked = UpdateRelay::default();
        blocked.heartbeat(beat("1.0.0", Some("needs an admin password")), now);
        assert_eq!(
            blocked.request_refreshing(&check, now, None).await,
            Err(Refusal::Blocked("needs an admin password".to_string()))
        );

        let busy = attached(now);
        busy.request(Some("1.1.0"), now, None).unwrap();
        assert_eq!(
            busy.request_refreshing(&check, now, None).await,
            Err(Refusal::InFlight)
        );

        assert_eq!(origin.requests(), 0);
    }
}

#[test]
fn requests_follow_semver_precedence_including_prereleases() {
    for (current, offered, upgrade) in [
        (
            "9.2.0-nightly.20261116.2",
            "9.2.0-nightly.20261116.10",
            true,
        ),
        ("9.2.0-nightly.20261116.1", "9.2.0", true),
        ("9.2.0-nightly.20261116.1", "9.1.0", false),
        ("9.2.0", "9.2.0-beta.1", false),
        ("9.2.0+a", "9.2.0+z", false),
        ("unknown", "9.2.0", false),
    ] {
        let now = Instant::now();
        let relay = UpdateRelay::default();
        relay.heartbeat(beat(current, None), now);
        assert_eq!(
            relay.request(Some(offered), now, None).is_ok(),
            upgrade,
            "{current} -> {offered}"
        );
    }
}
