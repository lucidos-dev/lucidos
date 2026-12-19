use super::*;
use lucidos_diagnostic_log::{
    line, private,
    writer::{rotated_name, Record, FILE_NAME, LEGACY_ROTATED_FILE_NAME},
};

const TEST_BUILD: &str = "test-build";

fn record(ts: &str, text: &str) -> Record {
    Record {
        ts: ts.into(),
        pid: 4,
        label: "Test".into(),
        msg: "CACHE_PRIVATE_MARKER".into(),
        line: Some(line!("failure {}", private(text))),
    }
}
fn fixture_now() -> DateTime<Utc> {
    "2026-11-16T12:00:00Z".parse().unwrap()
}
fn roots() -> (tempfile::TempDir, Sources) {
    let dir = tempfile::tempdir().unwrap();
    let mut sources = Sources::new(
        &dir.path().join("workspace"),
        &dir.path().join("gateway"),
        Some(dir.path().join("client")),
        TEST_BUILD,
    );
    sources.clock = fixture_now;
    (dir, sources)
}
fn write(sources: &Sources, source: Source, name: &str, records: &[Record]) {
    let dir = sources
        .logs
        .iter()
        .find(|(kind, _)| *kind == source)
        .unwrap()
        .1
        .as_ref()
        .unwrap();
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join(name),
        records
            .iter()
            .map(|r| serde_json::to_string(r).unwrap() + "\n")
            .collect::<String>(),
    )
    .unwrap();
}
fn unpack(bytes: &[u8]) -> Bundle {
    serde_json::from_slice(&zstd::stream::decode_all(bytes).unwrap()).unwrap()
}

#[test]
fn engine_down_keeps_all_four_logs_and_lists_missing_parts() {
    let (_dir, sources) = roots();
    for (i, source) in [
        Source::Engine,
        Source::Gateway,
        Source::Client,
        Source::ClientRelaunch,
    ]
    .into_iter()
    .enumerate()
    {
        write(
            &sources,
            source,
            FILE_NAME,
            &[record(
                &format!("2026-11-16T00:00:0{}Z", 4 - i),
                "PRIVATE_MARKER",
            )],
        );
    }
    std::fs::write(
        sources.logs[1].1.as_ref().unwrap().join("client.log"),
        "RAW_MARKER",
    )
    .unwrap();
    let owner = unpack(&build(&sources, None, Destination::Owner, MAX_COMPRESSED_BYTES).unwrap());
    assert_eq!(owner.timeline.len(), 4);
    assert!(owner.timeline.windows(2).all(|w| w[0].ts <= w[1].ts));
    for source in [
        Source::Events,
        Source::Faults,
        Source::EngineStatus,
        Source::Config,
    ] {
        assert_eq!(
            owner.manifest.sources[&source].missing,
            Some(Missing::EngineUnavailable)
        );
    }
    let bytes = build(
        &sources,
        None,
        Destination::Maintainer,
        MAX_COMPRESSED_BYTES,
    )
    .unwrap();
    let decoded = String::from_utf8(zstd::stream::decode_all(bytes.as_slice()).unwrap()).unwrap();
    for marker in ["PRIVATE_MARKER", "CACHE_PRIVATE_MARKER", "RAW_MARKER"] {
        assert!(!decoded.contains(marker));
    }
    assert!(decoded.contains("<text 14 chars>"));
}

#[test]
fn rotation_legacy_invalid_and_offset_timestamps_are_explicit() {
    let (_dir, sources) = roots();
    let mut legacy = record("2026-11-16T01:00:00+01:00", "unused");
    legacy.line = None;
    write(
        &sources,
        Source::Engine,
        LEGACY_ROTATED_FILE_NAME,
        &[legacy],
    );
    write(
        &sources,
        Source::Engine,
        FILE_NAME,
        &[record("bad", "invalid")],
    );
    let bundle = unpack(
        &build(
            &sources,
            None,
            Destination::Maintainer,
            MAX_COMPRESSED_BYTES,
        )
        .unwrap(),
    );
    assert_eq!(bundle.timeline[0].ts, "2026-11-16T00:00:00.000Z");
    assert_eq!(bundle.timeline[0].message, "<unstructured line>");
    assert_eq!(bundle.manifest.sources[&Source::Engine].invalid_lines, 1);
}

#[test]
fn compression_cap_keeps_a_suffix_and_reports_every_trimmed_line() {
    let (_dir, sources) = roots();
    let records = (0..300)
        .map(|i| {
            record(
                &format!("2026-11-16T00:{:02}:{:02}Z", i / 60, i % 60),
                &format!("{i:08x} {}", (i as u64).wrapping_mul(0xafe1234321)),
            )
        })
        .collect::<Vec<_>>();
    write(&sources, Source::Engine, FILE_NAME, &records);
    let full = build(&sources, None, Destination::Owner, MAX_COMPRESSED_BYTES).unwrap();
    assert_eq!(
        build(&sources, None, Destination::Owner, full.len())
            .unwrap()
            .len(),
        full.len()
    );
    let cap = full.len() / 2;
    let bytes = build(&sources, None, Destination::Owner, cap).unwrap();
    assert!(bytes.len() <= cap);
    let bundle = unpack(&bytes);
    assert!(!bundle.timeline.is_empty());
    assert_eq!(
        bundle.manifest.trimmed_lines + bundle.timeline.len(),
        records.len()
    );
    assert_eq!(
        bundle.timeline.last().unwrap().message,
        records.last().unwrap().render(Destination::Owner)
    );
    assert!(build(&sources, None, Destination::Owner, 1).is_err());
}

#[test]
fn expanded_cap_trims_repetitive_lines_even_when_compressed_size_fits() {
    let (_dir, sources) = roots();
    let records = (0..100)
        .map(|i| {
            record(
                &format!("2026-11-16T00:{:02}:{:02}Z", i / 60, i % 60),
                &"repetitive text ".repeat(100),
            )
        })
        .collect::<Vec<_>>();
    write(&sources, Source::Engine, FILE_NAME, &records);
    let full = unpack(&build(&sources, None, Destination::Owner, MAX_COMPRESSED_BYTES).unwrap());
    let expanded = serde_json::to_vec(&full).unwrap().len() / 2;
    let bytes = compress_to_limits(full, MAX_COMPRESSED_BYTES, expanded).unwrap();
    let json = zstd::stream::decode_all(bytes.as_slice()).unwrap();
    assert!(json.len() <= expanded);
    let bundle: Bundle = serde_json::from_slice(&json).unwrap();
    assert!(bundle.manifest.trimmed_lines > 0);
    assert_eq!(
        bundle.manifest.trimmed_lines + bundle.timeline.len(),
        records.len()
    );
    let cap_error = compress_to_limits(bundle, MAX_COMPRESSED_BYTES, 1).unwrap_err();
    assert!(cap_error.is::<MetadataExceedsBundleCap>());
}

#[test]
fn snapshot_records_and_crash_leftovers_are_rendered_without_raw_fields() {
    let (_dir, sources) = roots();
    let root = sources.workspace.as_ref().unwrap().join(".lucidos");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("engine.last-death.json"), r#"{"old_pid":7,"exit_code":139,"died_at":"2026-11-16T00:00:00Z","supervisor_pid":9,"unknown":"DEATH_PRIVATE_MARKER"}"#).unwrap();
    let snapshot = Snapshot {
        events: vec![record("2026-11-16T00:00:01Z", "EVENT_PRIVATE_MARKER")],
        faults: vec![record("2026-11-16T00:00:02Z", "FAULT_PRIVATE_MARKER")],
        ..Default::default()
    };
    let bytes = build(
        &sources,
        Some(snapshot),
        Destination::Maintainer,
        MAX_COMPRESSED_BYTES,
    )
    .unwrap();
    let text = String::from_utf8(zstd::stream::decode_all(bytes.as_slice()).unwrap()).unwrap();
    assert!(!text.contains("PRIVATE_MARKER"));
    let bundle = unpack(&bytes);
    assert_eq!(bundle.timeline.len(), 3);
    assert_eq!(bundle.manifest.sources[&Source::LastDeath].lines, 1);
    assert_eq!(bundle.manifest.sources[&Source::Events].missing, None);
}

#[test]
fn context_note_and_timeline_are_rendered_for_the_destination() {
    use lucidos_diagnostic_log::bundle::{Note, ReportContext};
    let (_dir, sources) = roots();
    let context = ReportContext {
        thread_id: "11111111-2222-3333-4444-555555555555".parse().unwrap(),
        failed_event_id: None,
    };
    let secret = "registered-bundle-note-value";
    lucidos_diagnostic_log::sanitize::register_secret_values([secret.into()]);
    let note = Note::new(&format!("  OWNER_NOTE_MARKER\n{secret}\n")).unwrap();
    let options = || SnapshotRequest {
        context: Some(context),
        note: Some(note.clone()),
    };
    for destination in [Destination::Maintainer, Destination::Owner] {
        let snapshot = Snapshot {
            thread_timeline: Some(ThreadTimeline::Available(vec![record(
                "2026-11-16T00:00:00Z",
                "THREAD_PRIVATE_MARKER",
            )])),
            note: Some(note.clone()),
            ..Default::default()
        };
        let report = build_report(
            &sources,
            Some(snapshot),
            destination,
            options(),
            MAX_COMPRESSED_BYTES,
        )
        .unwrap();
        let bundle = unpack(&report.bytes);
        assert_eq!(bundle.manifest.context, Some(context));
        assert_eq!(
            bundle.manifest.note.unwrap().as_str(),
            "  OWNER_NOTE_MARKER\n[REDACTED]\n"
        );
        assert_eq!(bundle.timeline[0].source, Source::ThreadTimeline);
        assert_eq!(
            bundle.timeline[0].message.contains("THREAD_PRIVATE_MARKER"),
            destination == Destination::Owner
        );
    }
    assert!(build_report(
        &sources,
        None,
        Destination::Maintainer,
        options(),
        MAX_COMPRESSED_BYTES,
    )
    .is_err());
    let report = build_report(
        &sources,
        None,
        Destination::Maintainer,
        SnapshotRequest {
            context: Some(context),
            note: None,
        },
        MAX_COMPRESSED_BYTES,
    )
    .unwrap();
    assert_eq!(
        unpack(&report.bytes).manifest.sources[&Source::ThreadTimeline].missing,
        Some(Missing::EngineUnavailable)
    );
}

#[test]
fn symlink_and_invalid_segments_never_disappear_from_the_manifest() {
    use std::os::unix::fs::symlink;
    let (dir, sources) = roots();
    let logdir = sources.logs[0].1.as_ref().unwrap();
    std::fs::create_dir_all(logdir).unwrap();
    let raw = dir.path().join("raw.log");
    std::fs::write(
        &raw,
        serde_json::to_vec(&record("2026-11-16T00:00:00Z", "RAW_PRIVATE_MARKER")).unwrap(),
    )
    .unwrap();
    symlink(&raw, logdir.join(FILE_NAME)).unwrap();
    let bundle = unpack(&build(&sources, None, Destination::Owner, MAX_COMPRESSED_BYTES).unwrap());
    assert!(bundle.timeline.is_empty());
    assert_eq!(
        bundle.manifest.sources[&Source::Engine].missing,
        Some(Missing::Unreadable)
    );
    assert_eq!(
        bundle.manifest.sources[&Source::Engine].unreadable_segments,
        1
    );
}

#[tokio::test]
async fn socket_snapshot_and_engine_down_fallback() {
    use axum::{routing::get, Json};
    let dir = lucidos_gateway_base::engine_hop::test_engine::scratch();
    let snapshot = Snapshot {
        events: vec![record("2026-11-16T00:00:00Z", "SOCKET_PRIVATE_MARKER")],
        ..Default::default()
    };
    let snapshot = std::sync::Arc::new(snapshot);
    let address = lucidos_gateway_base::engine_hop::test_engine::serve(
        &dir,
        axum::Router::new().route(
            "/api/v1/engine/diagnostic-snapshot",
            get(move || {
                let snapshot = snapshot.clone();
                async move { Json(serde_json::to_value(&*snapshot).unwrap()) }
            }),
        ),
    );
    let options = SnapshotRequest::default();
    let SnapshotOutcome::Ready(response) = request_snapshot(&address, "test-token", &options).await
    else {
        panic!("expected Ready snapshot");
    };
    assert_eq!(response.events.len(), 1);
    let (_dir, sources) = roots();
    let bytes = build(
        &sources,
        Some(response),
        Destination::Maintainer,
        MAX_COMPRESSED_BYTES,
    )
    .unwrap();
    let text = String::from_utf8(zstd::stream::decode_all(bytes.as_slice()).unwrap()).unwrap();
    assert!(!text.contains("SOCKET_PRIVATE_MARKER"));
    let down = lucidos_gateway_base::engine_hop::test_engine::unreachable(&dir);
    assert!(matches!(
        request_snapshot(&down, "test-token", &options).await,
        SnapshotOutcome::Unreachable
    ));
    let invalid_dir = tempfile::tempdir().unwrap();
    let invalid = lucidos_gateway_base::engine_hop::test_engine::serve(
        &invalid_dir,
        axum::Router::new().route(
            "/api/v1/engine/diagnostic-snapshot",
            get(|| async { "not-json" }),
        ),
    );
    assert!(matches!(
        request_snapshot(&invalid, "test-token", &options).await,
        SnapshotOutcome::InvalidResponse
    ));
}

#[test]
fn note_masking_failure_explains_each_snapshot_outcome() {
    let not_running = SnapshotOutcome::EngineNotRunning
        .note_masking_failure()
        .user_message;
    assert!(not_running.contains("not running"));
    assert!(not_running.contains("prepare logs without it"));
    assert!(!not_running.contains("send logs"));
    assert!(SnapshotOutcome::TimedOut
        .note_masking_failure()
        .user_message
        .contains("timed out"));
    assert!(SnapshotOutcome::Refused(503)
        .note_masking_failure()
        .user_message
        .contains("HTTP 503"));
    assert!(SnapshotOutcome::Unreachable
        .note_masking_failure()
        .user_message
        .contains("could not reach"));
    assert!(SnapshotOutcome::InvalidResponse
        .note_masking_failure()
        .user_message
        .contains("unreadable diagnostic snapshot"));
    assert!(SnapshotOutcome::RequestFailed
        .note_masking_failure()
        .user_message
        .contains("could not build"));
    assert!(SnapshotOutcome::Ready(Snapshot::default())
        .note_masking_failure()
        .user_message
        .contains("masked note"));
}

const FILLER_LINES: usize = 160;

fn raw_record(ts: DateTime<Utc>, msg: String) -> Record {
    Record {
        ts: ts.to_rfc3339(),
        pid: 4,
        label: "Test".into(),
        msg,
        line: None,
    }
}

/// About 16 MB of records, one second apart, ending with `last_text`. Raw
/// messages, because a structured line bounds its values.
fn busy_segment(from: DateTime<Utc>, last_text: &str) -> Vec<Record> {
    let padding = "f".repeat(100 * 1024);
    let mut records: Vec<Record> = (0..FILLER_LINES)
        .map(|i| {
            let ts = from + chrono::Duration::seconds(i as i64);
            raw_record(ts, format!("filler {i} {padding}"))
        })
        .collect();
    let end = from + chrono::Duration::seconds(FILLER_LINES as i64);
    records.push(raw_record(end, last_text.into()));
    records
}

fn span_of(records: &[Record]) -> (DateTime<Utc>, DateTime<Utc>) {
    let ts = |r: &Record| r.ts.parse::<DateTime<Utc>>().unwrap();
    (ts(&records[0]), ts(records.last().unwrap()))
}

#[test]
fn a_bundle_scans_the_newest_history_within_its_budget_and_names_what_it_skipped() {
    let (_dir, sources) = roots();
    let hour = |h: i64| fixture_now() - chrono::Duration::hours(h);
    let oldest = busy_segment(hour(6), "crash outside the budget");
    let middle = busy_segment(hour(4), "middle end");
    let active = busy_segment(hour(2), "crash at the end");
    let (first, last) = span_of(&oldest);
    write(
        &sources,
        Source::Engine,
        &rotated_name(1, first, last),
        &oldest,
    );
    let (first, middle_last) = span_of(&middle);
    write(
        &sources,
        Source::Engine,
        &rotated_name(2, first, middle_last),
        &middle,
    );
    write(&sources, Source::Engine, FILE_NAME, &active);

    let full_bytes = build(&sources, None, Destination::Owner, MAX_COMPRESSED_BYTES).unwrap();
    let full = unpack(&full_bytes);
    let engine = &full.manifest.sources[&Source::Engine];
    assert_eq!(engine.scan_covered_from, Some(last));
    assert_eq!(engine.missing, None);
    let messages = |bundle: &Bundle| -> Vec<String> {
        bundle
            .timeline
            .iter()
            .map(|line| line.message.clone())
            .collect()
    };
    let all = messages(&full);
    assert!(!all.iter().any(|m| m.contains("crash outside the budget")));
    assert!(all.iter().any(|m| m.contains("middle end")));
    let held: usize = full.timeline.iter().map(|line| line.message.len()).sum();
    assert!(held as u64 <= SCAN_BUDGET_BYTES, "{held}");

    let cap = full_bytes.len() / 4;
    let capped = unpack(&build(&sources, None, Destination::Owner, cap).unwrap());
    assert!(capped.manifest.trimmed_lines > 0);
    assert!(capped
        .timeline
        .last()
        .unwrap()
        .message
        .contains("crash at the end"));
}

#[test]
fn the_newest_records_buffer_drops_the_oldest_first() {
    let mut newest = NewestRecords::default();
    let line = |text: &str| TimelineLine {
        ts: String::new(),
        source: Source::Engine,
        pid: 1,
        message: text.into(),
    };
    let ts = fixture_now();
    newest.push((ts, 2, 0), line("newer segment"), 30);
    newest.push((ts, 1, 0), line("older segment, line 0"), 30);
    newest.push((ts, 1, 1), line("older segment, line 1"), 30);
    let kept: Vec<&str> = newest.kept.values().map(|l| l.message.as_str()).collect();
    assert_eq!(kept, ["newer segment"]);
    assert_eq!(newest.dropped, 2);
    assert!(newest.bytes <= 30);
}
