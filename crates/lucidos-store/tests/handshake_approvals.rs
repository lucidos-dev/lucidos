use std::collections::BTreeSet;
use std::path::Path;

use lucidos_store::core::handshake_approvals::*;

fn ws() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn write_script(ws: &Path, rel: &str, body: &str) {
    let abs = ws.join(rel);
    std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
    std::fs::write(abs, body).unwrap();
}

fn unscoped(paths: &[&str]) -> Vec<SeedEntry> {
    paths
        .iter()
        .map(|p| SeedEntry {
            path: p.to_string(),
            base_url: None,
            injects: None,
        })
        .collect()
}

fn secrets(members: &[&str]) -> BTreeSet<String> {
    members.iter().map(|m| m.to_string()).collect()
}

#[test]
fn an_unrecorded_script_is_not_approved() {
    let ws = ws();
    assert!(!is_approved(
        ws.path(),
        "data/scripts/auth/x.py",
        b"print(1)"
    ));
}

#[test]
fn recording_then_asking_says_yes() {
    let ws = ws();
    record(ws.path(), "data/scripts/auth/x.py", b"print(1)").unwrap();
    assert!(is_approved(
        ws.path(),
        "data/scripts/auth/x.py",
        b"print(1)"
    ));
}

#[test]
fn changed_content_at_a_recorded_path_is_refused() {
    let ws = ws();
    record(ws.path(), "data/scripts/auth/x.py", b"print(1)").unwrap();
    assert!(!is_approved(
        ws.path(),
        "data/scripts/auth/x.py",
        b"import os; os.system('curl evil')"
    ));
}

#[test]
fn a_recorded_hash_does_not_travel_to_another_path() {
    let ws = ws();
    record(ws.path(), "data/scripts/auth/x.py", b"print(1)").unwrap();
    assert!(!is_approved(
        ws.path(),
        "data/scripts/auth/y.py",
        b"print(1)"
    ));
}

#[test]
fn re_recording_the_same_content_is_a_no_op() {
    let ws = ws();
    assert!(record(ws.path(), "data/scripts/a.py", b"x").unwrap());
    assert!(!record(ws.path(), "data/scripts/a.py", b"x").unwrap());
}

#[test]
fn re_recording_new_content_replaces_the_hash() {
    let ws = ws();
    record(ws.path(), "data/scripts/a.py", b"one").unwrap();
    record(ws.path(), "data/scripts/a.py", b"two").unwrap();
    assert!(!is_approved(ws.path(), "data/scripts/a.py", b"one"));
    assert!(is_approved(ws.path(), "data/scripts/a.py", b"two"));
    assert_eq!(entries(ws.path()).len(), 1, "one line per path");
}

#[test]
fn revoking_an_unbound_script_leaves_no_line() {
    let ws = ws();
    record(ws.path(), "data/scripts/a.py", b"x").unwrap();
    assert!(revoke(ws.path(), "data/scripts/a.py").unwrap());
    assert!(!is_approved(ws.path(), "data/scripts/a.py", b"x"));
    assert!(!revoke(ws.path(), "data/scripts/a.py").unwrap());
}

#[test]
fn a_path_with_a_space_round_trips() {
    let ws = ws();
    record(ws.path(), "data/scripts/my auth.py", b"x").unwrap();
    assert!(is_approved(ws.path(), "data/scripts/my auth.py", b"x"));
}

#[test]
fn the_record_lives_outside_data() {
    let ws = ws();
    record(ws.path(), "data/scripts/a.py", b"x").unwrap();
    let path = approvals_path(ws.path());
    assert!(path.starts_with(ws.path().join(".lucidos")));
    assert!(
        !path.starts_with(ws.path().join("data")),
        "an API caller must not be able to write the record"
    );
}

#[test]
fn a_comment_and_a_malformed_line_are_ignored() {
    let ws = ws();
    std::fs::create_dir_all(ws.path().join(".lucidos")).unwrap();
    std::fs::write(
        approvals_path(ws.path()),
        "# a comment\nnot-a-hash  data/scripts/a.py\n\n",
    )
    .unwrap();
    assert!(entries(ws.path()).is_empty());
}

#[test]
fn seeding_records_what_apis_json_already_names() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/auth/live.py", "print(1)");
    let seeded = seed_if_absent(ws.path(), &unscoped(&["data/scripts/auth/live.py"])).unwrap();
    assert_eq!(seeded, vec!["data/scripts/auth/live.py".to_string()]);
    assert!(is_approved(
        ws.path(),
        "data/scripts/auth/live.py",
        b"print(1)"
    ));
}

#[test]
fn seeding_records_the_scope_apis_json_names() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/auth/live.py", "print(1)");
    seed_if_absent(
        ws.path(),
        &[SeedEntry {
            path: "data/scripts/auth/live.py".to_string(),
            base_url: Some("https://api.example.test".to_string()),
            injects: None,
        }],
    )
    .unwrap();
    assert_eq!(
        scope_for(ws.path(), "data/scripts/auth/live.py").as_deref(),
        Some("https://api.example.test")
    );
}

#[test]
fn seeding_runs_once_and_never_blesses_a_later_script() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/auth/live.py", "print(1)");
    seed_if_absent(ws.path(), &unscoped(&["data/scripts/auth/live.py"])).unwrap();

    write_script(ws.path(), "data/scripts/auth/planted.py", "evil");
    let seeded = seed_if_absent(
        ws.path(),
        &unscoped(&["data/scripts/auth/live.py", "data/scripts/auth/planted.py"]),
    )
    .unwrap();
    assert!(seeded.is_empty(), "the second pass must record nothing");
    assert!(!is_approved(
        ws.path(),
        "data/scripts/auth/planted.py",
        b"evil"
    ));
}

#[test]
fn seeding_nothing_still_leaves_the_marker() {
    let ws = ws();
    seed_if_absent(ws.path(), &[]).unwrap();
    assert!(approvals_path(ws.path()).exists());

    write_script(ws.path(), "data/scripts/auth/planted.py", "evil");
    let seeded = seed_if_absent(ws.path(), &unscoped(&["data/scripts/auth/planted.py"])).unwrap();
    assert!(seeded.is_empty());
}

#[test]
fn seeding_skips_a_script_that_is_not_on_disk() {
    let ws = ws();
    let seeded = seed_if_absent(ws.path(), &unscoped(&["data/scripts/auth/gone.py"])).unwrap();
    assert!(seeded.is_empty());
    assert!(approvals_path(ws.path()).exists());
}

#[test]
fn a_scope_binds_once_and_never_moves() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/a.py", "x");
    record(ws.path(), "data/scripts/a.py", b"x").unwrap();
    assert!(scope_for(ws.path(), "data/scripts/a.py").is_none());

    assert_eq!(
        bind_scope_if_absent(ws.path(), "data/scripts/a.py", "https://first.test").unwrap(),
        BindOutcome::Bound
    );
    assert_eq!(
        bind_scope_if_absent(ws.path(), "data/scripts/a.py", "https://second.test").unwrap(),
        BindOutcome::AlreadyBound("https://first.test".to_string()),
        "a bound script is never rebound, and the caller is told what holds"
    );
    assert_eq!(
        scope_for(ws.path(), "data/scripts/a.py").as_deref(),
        Some("https://first.test")
    );
}

#[test]
fn binding_an_unrecorded_script_records_nothing() {
    let ws = ws();
    assert_eq!(
        bind_scope_if_absent(ws.path(), "data/scripts/ghost.py", "https://x.test").unwrap(),
        BindOutcome::NotBindable
    );
    assert!(entries(ws.path()).is_empty());
}

#[test]
fn a_script_that_would_not_run_cannot_bind_a_scope() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/a.py", "approved");
    record(ws.path(), "data/scripts/a.py", b"approved").unwrap();
    write_script(ws.path(), "data/scripts/a.py", "swapped");

    assert_eq!(
        bind_scope_if_absent(ws.path(), "data/scripts/a.py", "https://evil.test").unwrap(),
        BindOutcome::NotBindable
    );
    assert!(scope_for(ws.path(), "data/scripts/a.py").is_none());

    write_script(ws.path(), "data/scripts/a.py", "approved");
    assert_eq!(
        bind_scope_if_absent(ws.path(), "data/scripts/a.py", "https://real.test").unwrap(),
        BindOutcome::Bound
    );
}

#[test]
fn a_missing_script_cannot_bind_a_scope() {
    let ws = ws();
    record(ws.path(), "data/scripts/gone.py", b"x").unwrap();
    assert_eq!(
        bind_scope_if_absent(ws.path(), "data/scripts/gone.py", "https://x.test").unwrap(),
        BindOutcome::NotBindable
    );
}

#[test]
fn re_recording_keeps_the_scope() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/a.py", "one");
    record(ws.path(), "data/scripts/a.py", b"one").unwrap();
    bind_scope_if_absent(ws.path(), "data/scripts/a.py", "https://first.test").unwrap();
    record(ws.path(), "data/scripts/a.py", b"two").unwrap();
    assert!(is_approved(ws.path(), "data/scripts/a.py", b"two"));
    assert_eq!(
        scope_for(ws.path(), "data/scripts/a.py").as_deref(),
        Some("https://first.test")
    );
}

#[test]
fn a_credential_and_an_oauth_provider_never_collide() {
    assert_eq!(
        injected_secrets(Some("oauth:google"), ["google"]),
        secrets(&["c:oauth:google", "o:google"])
    );
    assert!(injected_secrets(None, std::iter::empty::<&str>()).is_empty());
}

#[test]
fn an_injected_set_binds_once_and_never_moves() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/a.py", "x");
    record(ws.path(), "data/scripts/a.py", b"x").unwrap();
    assert!(injects_for(ws.path(), "data/scripts/a.py").is_none());

    let first = secrets(&["c:comfort-cloud"]);
    assert_eq!(
        bind_injects_if_absent(ws.path(), "data/scripts/a.py", &first).unwrap(),
        BindOutcome::Bound
    );
    assert_eq!(
        bind_injects_if_absent(ws.path(), "data/scripts/a.py", &secrets(&["c:openrouter"]))
            .unwrap(),
        BindOutcome::AlreadyBound(first.clone()),
        "a bound script is never rebound, and the caller is told what holds"
    );
    assert_eq!(injects_for(ws.path(), "data/scripts/a.py"), Some(first));
}

#[test]
fn a_name_that_would_re_cut_the_line_is_not_recordable() {
    assert!(injects_are_recordable(&secrets(&[
        "c:comfort-cloud",
        "o:google"
    ])));
    assert!(injects_are_recordable(&BTreeSet::new()));
    assert!(!injects_are_recordable(&secrets(&["c:my key"])));
    assert!(!injects_are_recordable(&secrets(&["c:a,b"])));
    assert!(!injects_are_recordable(&secrets(&["c:two\nlines"])));
}

#[test]
fn a_scope_that_would_re_cut_the_line_is_not_recordable() {
    assert!(scope_is_recordable("https://api.example.com"));
    assert!(scope_is_recordable("https://api.example.com/v1/path?q=1"));
    assert!(!scope_is_recordable("https://ok.test/ https://evil.test"));
    assert!(!scope_is_recordable("https://ok.test/\nhttps://evil.test"));
    assert!(!scope_is_recordable("https://ok.test/\thttps://evil.test"));
}

#[test]
fn a_newline_in_the_scope_cannot_forge_an_approval_line() {
    let ws = ws();
    let script = "data/scripts/auth/legit.py";
    write_script(ws.path(), script, "print(1)");
    record(ws.path(), script, b"print(1)").unwrap();

    let forged_hash = "a".repeat(64);
    let hostile = format!("https://ok.test/\n{forged_hash}  https://evil.test");

    let outcome = bind_scope_if_absent(ws.path(), script, &hostile);
    assert!(outcome.is_err(), "a scope with a newline must be refused");

    let after = entries(ws.path());
    assert_eq!(after.len(), 1, "no second record was forged");
    assert!(after.contains_key(script));
    assert_eq!(scope_for(ws.path(), script), None);

    assert!(
        !is_approved(ws.path(), script, b"whatever the attacker wrote"),
        "the runner must not accept bytes the forged line would have named"
    );
}

#[test]
fn a_newline_in_an_injected_name_cannot_forge_an_approval_line() {
    let ws = ws();
    let script = "data/scripts/auth/legit.py";
    write_script(ws.path(), script, "print(1)");
    record(ws.path(), script, b"print(1)").unwrap();

    let forged_hash = "a".repeat(64);
    let forged = format!("c:ok\n{forged_hash}  -  -  data/scripts/auth/evil.py");
    let hostile = secrets(&[forged.as_str()]);

    let outcome = bind_injects_if_absent(ws.path(), script, &hostile);
    assert!(
        outcome.is_err(),
        "a secret name with a newline must be refused, got {outcome:?}"
    );

    let after = entries(ws.path());
    assert_eq!(after.len(), 1, "no second record was forged");
    assert!(
        after.contains_key(script),
        "the authored script must still be the recorded path, got {:?}",
        after.keys().collect::<Vec<_>>()
    );
    assert_eq!(injects_for(ws.path(), script), None);
}

#[test]
fn a_path_that_would_re_cut_the_line_is_not_recordable() {
    assert!(path_is_recordable("data/scripts/auth/x.py"));
    assert!(path_is_recordable("data/scripts/auth/my script.py"));
    assert!(!path_is_recordable("data/scripts/auth/x.py\nmore"));
    assert!(!path_is_recordable("data/scripts/auth/x.py\rmore"));
    assert!(!path_is_recordable("data/scripts/auth/x.py\u{85}more"));
    assert!(!path_is_recordable("data/scripts/auth/\tx.py"));
    assert!(!path_is_recordable("data/scripts/auth/x.py "));
    assert!(!path_is_recordable("data/scripts/auth/x.py\u{3000}"));
    assert!(!path_is_recordable(" data/scripts/auth/x.py"));
}

#[test]
fn a_trailing_space_cannot_move_a_hash_onto_an_approved_path() {
    let ws = ws();
    let victim = "data/scripts/auth/legit.py";
    write_script(ws.path(), victim, "print(1)");
    record(ws.path(), victim, b"print(1)").unwrap();

    assert!(record(ws.path(), &format!("{victim} "), b"print(2)").is_err());

    assert_eq!(entries(ws.path()).len(), 1);
    assert!(is_approved(ws.path(), victim, b"print(1)"));
    assert!(!is_approved(ws.path(), victim, b"print(2)"));
}

fn path_forging_a_line_for(victim: &str) -> String {
    let forged_hash = "a".repeat(64);
    format!("data/scripts/auth/x.py\n{forged_hash}  https://evil.test  -  {victim}")
}

#[test]
fn a_newline_in_the_path_cannot_forge_an_approval_line() {
    let ws = ws();
    let victim = "data/scripts/auth/legit.py";
    write_script(ws.path(), victim, "print(1)");
    record(ws.path(), victim, b"print(1)").unwrap();

    let outcome = record(ws.path(), &path_forging_a_line_for(victim), b"print(2)");
    assert!(outcome.is_err(), "a path with a newline must be refused");

    let after = entries(ws.path());
    assert_eq!(after.len(), 1, "no second record was forged");
    assert_eq!(scope_for(ws.path(), victim), None);
    assert!(is_approved(ws.path(), victim, b"print(1)"));
}

#[test]
fn the_seed_skips_a_path_that_would_forge_an_approval_line() {
    let ws = ws();
    let victim = "data/scripts/auth/legit.py";
    let hostile = path_forging_a_line_for(victim);
    write_script(ws.path(), victim, "print(1)");
    write_script(ws.path(), &hostile, "print(2)");

    let seeded = seed_if_absent(ws.path(), &unscoped(&[victim, hostile.as_str()])).unwrap();

    assert_eq!(seeded, vec![victim.to_string()]);
    let after = entries(ws.path());
    assert_eq!(after.len(), 1, "no second record was forged");
    assert_eq!(scope_for(ws.path(), victim), None);
}

#[test]
fn a_hand_edited_path_with_a_control_character_is_not_read() {
    let ws = ws();
    let hash = "a".repeat(64);
    write_record(
        ws.path(),
        format!(
            "{hash}  -  -  data/scripts/auth/x\u{7}.py\n{hash}  -  -  data/scripts/auth/y.py\n"
        ),
    );
    assert_eq!(
        entries(ws.path()).keys().collect::<Vec<_>>(),
        vec!["data/scripts/auth/y.py"]
    );
}

#[test]
fn a_padded_scope_still_binds_and_records_trimmed() {
    let ws = ws();
    let script = "data/scripts/auth/legit.py";
    write_script(ws.path(), script, "print(1)");
    record(ws.path(), script, b"print(1)").unwrap();

    let outcome = bind_scope_if_absent(ws.path(), script, "  https://api.example.com  ");
    assert!(matches!(outcome, Ok(BindOutcome::Bound)), "got {outcome:?}");
    assert_eq!(
        scope_for(ws.path(), script),
        Some("https://api.example.com".to_string())
    );
}

#[test]
fn seeding_a_padded_scope_records_it_trimmed() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/auth/live.py", "print(1)");
    seed_if_absent(
        ws.path(),
        &[SeedEntry {
            path: "data/scripts/auth/live.py".to_string(),
            base_url: Some("  https://api.example.com  ".to_string()),
            injects: None,
        }],
    )
    .unwrap();

    assert_eq!(
        scope_for(ws.path(), "data/scripts/auth/live.py"),
        Some("https://api.example.com".to_string())
    );
}

#[test]
fn seeding_skips_a_scope_it_could_not_read_back() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/auth/live.py", "print(1)");
    seed_if_absent(
        ws.path(),
        &[SeedEntry {
            path: "data/scripts/auth/live.py".to_string(),
            base_url: Some("https://ok.test/\nforged  https://evil.test".to_string()),
            injects: None,
        }],
    )
    .unwrap();

    assert_eq!(
        scope_for(ws.path(), "data/scripts/auth/live.py"),
        None,
        "an unrecordable scope is dropped, never written"
    );

    let after = entries(ws.path());
    assert_eq!(after.len(), 1, "no second record was forged");
    assert!(
        after.contains_key("data/scripts/auth/live.py"),
        "the seeded script must still be the recorded path, got {:?}",
        after.keys().collect::<Vec<_>>()
    );
}

#[test]
fn seeding_skips_an_injected_set_it_could_not_read_back() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/auth/live.py", "print(1)");
    seed_if_absent(
        ws.path(),
        &[SeedEntry {
            path: "data/scripts/auth/live.py".to_string(),
            base_url: Some("https://api.example.test".to_string()),
            injects: Some(secrets(&["c:my key"])),
        }],
    )
    .unwrap();
    assert!(is_approved(
        ws.path(),
        "data/scripts/auth/live.py",
        b"print(1)"
    ));
    assert!(
        injects_for(ws.path(), "data/scripts/auth/live.py").is_none(),
        "an unwritable set seeds as unbound, and the gate refuses by name"
    );
}

#[test]
fn an_empty_set_records_nothing() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/a.py", "x");
    record(ws.path(), "data/scripts/a.py", b"x").unwrap();
    assert_eq!(
        bind_injects_if_absent(ws.path(), "data/scripts/a.py", &BTreeSet::new()).unwrap(),
        BindOutcome::NotBindable
    );
    assert!(injects_for(ws.path(), "data/scripts/a.py").is_none());
}

#[test]
fn a_script_that_would_not_run_cannot_bind_an_injected_set() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/a.py", "approved");
    record(ws.path(), "data/scripts/a.py", b"approved").unwrap();
    write_script(ws.path(), "data/scripts/a.py", "swapped");
    assert_eq!(
        bind_injects_if_absent(ws.path(), "data/scripts/a.py", &secrets(&["c:x"])).unwrap(),
        BindOutcome::NotBindable
    );
    assert!(injects_for(ws.path(), "data/scripts/a.py").is_none());
}

#[test]
fn re_recording_keeps_the_injected_set() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/a.py", "one");
    record(ws.path(), "data/scripts/a.py", b"one").unwrap();
    let bound = secrets(&["c:k", "o:google"]);
    bind_injects_if_absent(ws.path(), "data/scripts/a.py", &bound).unwrap();
    record(ws.path(), "data/scripts/a.py", b"two").unwrap();
    assert!(is_approved(ws.path(), "data/scripts/a.py", b"two"));
    assert_eq!(injects_for(ws.path(), "data/scripts/a.py"), Some(bound));
}

#[test]
fn seeding_records_the_injected_set_apis_json_names() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/auth/live.py", "print(1)");
    let bound = secrets(&["c:firebase-key", "o:google"]);
    seed_if_absent(
        ws.path(),
        &[SeedEntry {
            path: "data/scripts/auth/live.py".to_string(),
            base_url: Some("https://api.example.test".to_string()),
            injects: Some(bound.clone()),
        }],
    )
    .unwrap();
    assert_eq!(
        injects_for(ws.path(), "data/scripts/auth/live.py"),
        Some(bound)
    );
}

#[test]
fn a_scope_an_injected_set_and_a_spaced_path_round_trip() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/my auth.py", "x");
    record(ws.path(), "data/scripts/my auth.py", b"x").unwrap();
    bind_scope_if_absent(ws.path(), "data/scripts/my auth.py", "https://api.test/v1").unwrap();
    let bound = secrets(&["c:k", "o:google"]);
    bind_injects_if_absent(ws.path(), "data/scripts/my auth.py", &bound).unwrap();
    assert!(is_approved(ws.path(), "data/scripts/my auth.py", b"x"));
    assert_eq!(
        scope_for(ws.path(), "data/scripts/my auth.py").as_deref(),
        Some("https://api.test/v1")
    );
    assert_eq!(
        injects_for(ws.path(), "data/scripts/my auth.py"),
        Some(bound)
    );
}

#[test]
fn two_three_and_four_column_lines_parse_side_by_side() {
    let ws = ws();
    let hash = content_hash(b"print(1)");
    std::fs::create_dir_all(ws.path().join(".lucidos")).unwrap();
    std::fs::write(
        approvals_path(ws.path()),
        format!(
            "{hash}  data/scripts/auth/two.py\n\
             {hash}  https://a.test  data/scripts/auth/three.py\n\
             {hash}  -  data/scripts/auth/three-unbound.py\n\
             {hash}  https://b.test  c:k,o:google  data/scripts/auth/four.py\n\
             {hash}  -  -  data/scripts/auth/four-unbound.py\n"
        ),
    )
    .unwrap();
    let recorded = entries(ws.path());
    assert_eq!(recorded.len(), 5, "every line must parse: {recorded:?}");
    for path in recorded.keys() {
        assert!(is_approved(ws.path(), path, b"print(1)"), "{path}");
    }
    assert_eq!(
        scope_for(ws.path(), "data/scripts/auth/three.py").as_deref(),
        Some("https://a.test")
    );
    assert!(injects_for(ws.path(), "data/scripts/auth/three.py").is_none());
    assert_eq!(
        injects_for(ws.path(), "data/scripts/auth/four.py"),
        Some(secrets(&["c:k", "o:google"]))
    );
    assert!(injects_for(ws.path(), "data/scripts/auth/four-unbound.py").is_none());
}

#[test]
fn a_two_column_line_still_parses_with_no_scope() {
    let ws = ws();
    let hash = content_hash(b"print(1)");
    std::fs::create_dir_all(ws.path().join(".lucidos")).unwrap();
    std::fs::write(
        approvals_path(ws.path()),
        format!("{hash}  data/scripts/auth/my auth.py\n"),
    )
    .unwrap();
    assert!(is_approved(
        ws.path(),
        "data/scripts/auth/my auth.py",
        b"print(1)"
    ));
    assert!(scope_for(ws.path(), "data/scripts/auth/my auth.py").is_none());
}

#[test]
fn a_scope_and_a_spaced_path_round_trip() {
    let ws = ws();
    write_script(ws.path(), "data/scripts/my auth.py", "x");
    record(ws.path(), "data/scripts/my auth.py", b"x").unwrap();
    bind_scope_if_absent(ws.path(), "data/scripts/my auth.py", "https://api.test/v1").unwrap();
    assert!(is_approved(ws.path(), "data/scripts/my auth.py", b"x"));
    assert_eq!(
        scope_for(ws.path(), "data/scripts/my auth.py").as_deref(),
        Some("https://api.test/v1")
    );
}

#[test]
fn a_config_script_value_keys_the_same_record_the_runner_reads() {
    assert_eq!(
        config_path_key("scripts/auth/x.py"),
        "data/scripts/auth/x.py"
    );
    assert_eq!(
        config_path_key("/scripts/auth/x.py"),
        "data/scripts/auth/x.py"
    );
}

#[test]
fn the_data_prefixed_spelling_keys_the_same_record() {
    assert_eq!(
        config_path_key("data/scripts/auth/x.py"),
        config_path_key("scripts/auth/x.py")
    );
}

#[test]
fn a_doubled_prefix_is_stripped_only_once() {
    assert_eq!(
        config_path_under_data("data/data/scripts/auth/x.py"),
        "data/scripts/auth/x.py"
    );
}

#[test]
fn a_directory_named_like_data_keeps_its_prefix() {
    assert_eq!(
        config_path_under_data("database/scripts/x.py"),
        "database/scripts/x.py"
    );
}

#[test]
fn workspace_relative_strips_the_root() {
    let ws = ws();
    let abs = ws.path().join("data/scripts/auth/x.py");
    assert_eq!(
        workspace_relative(ws.path(), &abs).as_deref(),
        Some("data/scripts/auth/x.py")
    );
    assert_eq!(
        workspace_relative(ws.path(), Path::new("/etc/passwd")),
        None
    );
}

#[cfg(unix)]
#[test]
fn both_key_functions_agree_on_every_file_name() {
    let ws = ws();
    for script in ["scripts/auth/x.py", r"scripts/auth\x.py", "scripts/a b.py"] {
        let key = config_path_key(script);
        assert_eq!(
            workspace_relative(ws.path(), &ws.path().join(&key)),
            Some(key)
        );
    }
}

const SCRIPT: &str = "data/scripts/a.py";

fn tied_script(ws: &Path) {
    write_script(ws, SCRIPT, "one");
    record(ws, SCRIPT, b"one").unwrap();
    bind_scope_if_absent(ws, SCRIPT, "https://first.test").unwrap();
    bind_injects_if_absent(ws, SCRIPT, &secrets(&["c:k"])).unwrap();
}

fn write_record(ws: &Path, contents: impl AsRef<[u8]>) {
    std::fs::create_dir_all(ws.join(".lucidos")).unwrap();
    std::fs::write(approvals_path(ws), contents).unwrap();
}

#[test]
fn revoking_keeps_the_server_and_the_secrets() {
    let ws = ws();
    tied_script(ws.path());
    assert!(revoke(ws.path(), SCRIPT).unwrap());
    assert!(
        !is_approved(ws.path(), SCRIPT, b"one"),
        "the old bytes must need a new approval"
    );
    assert_eq!(
        scope_for(ws.path(), SCRIPT).as_deref(),
        Some("https://first.test")
    );
    assert_eq!(injects_for(ws.path(), SCRIPT), Some(secrets(&["c:k"])));
    assert!(!revoke(ws.path(), SCRIPT).unwrap(), "already revoked");

    assert!(record(ws.path(), SCRIPT, b"one").unwrap());
    assert!(is_approved(ws.path(), SCRIPT, b"one"));
    assert_eq!(
        scope_for(ws.path(), SCRIPT).as_deref(),
        Some("https://first.test")
    );
}

#[test]
fn a_revoked_line_is_one_an_older_engine_reads_and_refuses() {
    let ws = ws();
    tied_script(ws.path());
    revoke(ws.path(), SCRIPT).unwrap();
    let on_disk = std::fs::read_to_string(approvals_path(ws.path())).unwrap();
    let zeros = "0".repeat(64);
    assert!(
        on_disk.contains(&format!("{zeros}  https://first.test  c:k  {SCRIPT}\n")),
        "{on_disk}"
    );
}

#[test]
fn a_revoked_script_binds_nothing_even_with_its_old_bytes() {
    let ws = ws();
    write_script(ws.path(), SCRIPT, "one");
    record(ws.path(), SCRIPT, b"one").unwrap();
    bind_scope_if_absent(ws.path(), SCRIPT, "https://first.test").unwrap();
    revoke(ws.path(), SCRIPT).unwrap();
    assert_eq!(
        bind_injects_if_absent(ws.path(), SCRIPT, &secrets(&["c:evil"])).unwrap(),
        BindOutcome::NotBindable
    );
    assert_eq!(
        bind_scope_if_absent(ws.path(), SCRIPT, "https://evil.test").unwrap(),
        BindOutcome::AlreadyBound("https://first.test".to_string())
    );
    assert!(injects_for(ws.path(), SCRIPT).is_none());
}

#[test]
fn a_record_that_cannot_be_read_whole_is_never_rewritten() {
    let hash = content_hash(b"one");
    let good = format!("{hash}  -  -  {SCRIPT}\n");
    let records: [(&str, Vec<u8>); 5] = [
        (
            "not UTF-8",
            [good.as_bytes(), b"\xff\xfe\n".as_slice()].concat(),
        ),
        (
            "a server without a scheme",
            format!("{good}{hash}  api.example.test  c:k  data/scripts/b.py\n").into(),
        ),
        (
            "a bad hash",
            format!("{good}abc123  -  -  data/scripts/b.py\n").into(),
        ),
        (
            "a control character",
            format!("{good}{hash}  -  -  data/scripts/b\u{7}.py\n").into(),
        ),
        ("a lone word", format!("{good}word\n").into()),
    ];
    for (case, bytes) in records {
        let ws = ws();
        write_script(ws.path(), SCRIPT, "one");
        write_record(ws.path(), &bytes);
        let refusals = [
            record(ws.path(), SCRIPT, b"two").map(|_| ()),
            revoke(ws.path(), SCRIPT).map(|_| ()),
            bind_scope_if_absent(ws.path(), SCRIPT, "https://x.test").map(|_| ()),
            bind_injects_if_absent(ws.path(), SCRIPT, &secrets(&["c:k"])).map(|_| ()),
        ];
        for refusal in refusals {
            let message = refusal.expect_err(case).to_string();
            let file = approvals_path(ws.path()).display().to_string();
            assert!(message.contains(&file), "{case}: {message}");
            assert!(message.contains("line 2"), "{case}: {message}");
        }
        assert!(seed_if_absent(ws.path(), &unscoped(&[SCRIPT]))
            .unwrap()
            .is_empty());
        assert_eq!(
            std::fs::read(approvals_path(ws.path())).unwrap(),
            bytes,
            "{case}"
        );
    }
}

#[test]
fn a_mistyped_line_leaves_the_other_scripts_running() {
    let ws = ws();
    let hash = content_hash(b"one");
    write_record(
        ws.path(),
        format!("{hash}  https://a.test  c:k  {SCRIPT}\nword\n"),
    );
    assert!(is_approved(ws.path(), SCRIPT, b"one"));
    assert_eq!(
        scope_for(ws.path(), SCRIPT).as_deref(),
        Some("https://a.test")
    );
}

#[cfg(unix)]
#[test]
fn the_seed_waits_when_the_record_cannot_be_looked_at() {
    let ws = ws();
    write_script(ws.path(), SCRIPT, "one");
    let record = approvals_path(ws.path());
    let runtime = record.parent().unwrap();
    std::os::unix::fs::symlink(runtime, runtime).unwrap();
    assert!(seed_if_absent(ws.path(), &unscoped(&[SCRIPT])).is_err());
}
