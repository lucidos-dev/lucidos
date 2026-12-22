use super::*;
use std::ops::ControlFlow;
use std::sync::Arc;

fn run(dir: &Path, query: &Query) -> std::io::Result<QueryResult> {
    super::run(dir, query, Source::Engine)
}

#[test]
fn source_selection_defaults_to_all_and_rejects_repeated_or_unknown_values() {
    for source in [Source::Engine, Source::Gateway, Source::Client] {
        assert!(parsed("").includes(source));
    }
    assert!(parsed("source=engine").engine_only());
    assert!(!parsed("source=gateway").includes(Source::Engine));
    assert!(parsed("source=client").includes(Source::Client));
    assert!(refused("source=all&source=client").contains("twice"));
    assert!(refused("source=other").contains("must be"));
}

#[test]
fn an_inbox_query_rejects_live_source_selection() {
    assert!(parse_inbox(Some("limit=5"), now()).is_ok());
    for source in ["all", "engine", "gateway", "client"] {
        let raw = format!("source={source}");
        let error = parse_inbox(Some(&raw), now()).unwrap_err();
        assert_eq!(error, "unknown parameter `source`");
    }
}

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-12T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn parsed(raw: &str) -> Query {
    parse(Some(raw), now()).unwrap_or_else(|e| panic!("{raw}: {e}"))
}

fn refused(raw: &str) -> String {
    parse(Some(raw), now()).expect_err(raw)
}

#[test]
fn an_empty_query_reads_the_last_hour_with_the_default_budgets() {
    let q = parse(None, now()).unwrap();
    assert_eq!(q.until, now());
    assert_eq!(q.since, now() - Duration::hours(1));
    assert_eq!((q.limit, q.byte_limit), (DEFAULT_LIMIT, DEFAULT_BYTE_LIMIT));
}

#[test]
fn times_take_rfc_3339_or_an_age() {
    let q = parsed("since=90m&until=2026-11-12T11%3A59%3A00%2B01%3A00");
    assert_eq!(q.since, now() - Duration::minutes(90));
    assert_eq!(q.until, now() - Duration::minutes(61));
    assert_eq!(parsed("since=3d").since, now() - Duration::days(3));
    assert_eq!(parsed("since=30s").since, now() - Duration::seconds(30));
    for bad in [
        "since=yesterday",
        "since=5w",
        "since=-2h",
        "since=h",
        "since=",
        "since=2%C2%B5",
        "since=5%EF%BD%8D",
    ] {
        assert!(refused(bad).contains("RFC 3339"), "{bad}");
    }
}

#[test]
fn the_window_is_at_most_seven_days_and_never_inverted() {
    parsed("since=7d");
    assert!(refused("since=8d").contains("7 days"));
    assert!(refused("since=1h&until=2h").contains("after"));
}

#[test]
fn contains_takes_at_most_four_filters_of_256_bytes() {
    let q = parsed("contains=a&contains=b&contains=c&contains=d");
    assert_eq!(q.contains, ["a", "b", "c", "d"]);
    assert!(refused("contains=a&contains=b&contains=c&contains=d&contains=e").contains("at most"));
    parsed(&format!("contains={}", "x".repeat(MAX_FILTER_BYTES)));
    assert!(refused(&format!("contains={}", "x".repeat(MAX_FILTER_BYTES + 1))).contains("256"));
    assert!(refused("contains=").contains("empty"));
}

#[test]
fn a_regex_is_bounded_in_length_and_compiled_size() {
    parsed("regex=%5BVoice%5D.*pid");
    parsed(&format!("regex={}", "a".repeat(MAX_FILTER_BYTES)));
    assert!(refused(&format!("regex={}", "a".repeat(MAX_FILTER_BYTES + 1))).contains("256"));
    assert!(refused("regex=(unclosed").contains("compile"));
    assert!(refused("regex=(%5Cw%7B100%7D)%7B100%7D").contains("compile"));
    assert!(refused("regex=a&regex=b").contains("twice"));
}

#[test]
fn label_and_pid_are_checked() {
    parsed(&format!("label={}", "L".repeat(MAX_LABEL_BYTES)));
    assert!(refused(&format!("label={}", "L".repeat(MAX_LABEL_BYTES + 1))).contains("64"));
    assert_eq!(parsed("pid=77210").pid, Some(77210));
    assert!(refused("pid=abc").contains("process id"));
}

#[test]
fn budgets_clamp_to_their_maximum_and_refuse_zero() {
    let q = parsed("limit=5000&byte_limit=999999999");
    assert_eq!((q.limit, q.byte_limit), (MAX_LIMIT, MAX_BYTE_LIMIT));
    let q = parsed("limit=2000&byte_limit=262144");
    assert_eq!((q.limit, q.byte_limit), (MAX_LIMIT, MAX_BYTE_LIMIT));
    assert!(refused("limit=0").contains("positive"));
    assert!(refused("byte_limit=lots").contains("positive"));
}

#[test]
fn an_unknown_or_repeated_parameter_refuses() {
    assert!(refused("path=/etc/passwd").contains("unknown parameter `path`"));
    assert!(refused("since=1h&since=2h").contains("twice"));
}

fn line(ts: &str, pid: u32, label: &str, msg: &str) -> String {
    serde_json::json!({ "ts": ts, "pid": pid, "label": label, "msg": msg }).to_string()
}

fn segment(dir: &Path, name: &str, lines: &[String]) {
    std::fs::write(dir.join(name), lines.join("\n") + "\n").unwrap();
}

const GH_TOKEN: &str = "ghp_Ab3dEf6hIj9kLm2nOp5qRs8tUv1wXy4zAb7d";

#[test]
fn a_raw_secret_on_disk_is_masked_when_read() {
    let tmp = tempfile::tempdir().unwrap();
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[line(
            "2026-11-12T11:30:00.000Z",
            7,
            "Engine",
            &format!("[Voice] token {GH_TOKEN} at https://x.example/cb?code=abc\nforged line"),
        )],
    );
    let result = run(tmp.path(), &parsed("")).unwrap();
    assert_eq!(result.returned, 1);
    assert_eq!(
        result.lines[0].msg,
        "[Voice] token ghp_[REDACTED] at https://x.example/cb?[query omitted]\\nforged line"
    );
}

#[test]
fn a_filter_cannot_probe_a_masked_value() {
    let tmp = tempfile::tempdir().unwrap();
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[line("2026-11-12T11:30:00.000Z", 7, "Engine", GH_TOKEN)],
    );
    for probe in ["contains=ghp_Ab3d", "regex=ghp_A"] {
        assert_eq!(
            run(tmp.path(), &parsed(probe)).unwrap().returned,
            0,
            "{probe}"
        );
    }
}

#[test]
fn the_newest_matches_come_back_oldest_first_across_both_segments() {
    let tmp = tempfile::tempdir().unwrap();
    segment(
        tmp.path(),
        writer::LEGACY_ROTATED_FILE_NAME,
        &[
            line("2026-11-12T11:10:00.000Z", 7, "Engine", "[Voice] one"),
            line("2026-11-12T11:20:00.000Z", 7, "Engine", "[Voice] two"),
        ],
    );
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[
            line("2026-11-12T11:30:00.000Z", 8, "Engine", "[Voice] three"),
            line("2026-11-12T11:35:00.000Z", 8, "Push", "other"),
            "not json".to_string(),
            line("2026-11-12T11:40:00.000Z", 8, "Engine", "[Voice] four"),
        ],
    );
    let result = run(tmp.path(), &parsed("label=voice&limit=2")).unwrap();
    let msgs: Vec<&str> = result.lines.iter().map(|r| r.msg.as_str()).collect();
    assert_eq!(msgs, ["[Voice] three", "[Voice] four"]);
    assert_eq!(result.earlier_matches, 2);
    assert!(!result.truncated);
    assert!(result.hint.unwrap().contains("limit"));
    assert_eq!(
        result.coverage_starts_at.as_deref(),
        Some("2026-11-12T11:10:00+00:00")
    );

    let by_label = run(tmp.path(), &parsed("label=push")).unwrap();
    assert_eq!(by_label.lines[0].msg, "other");
    let by_pid = run(tmp.path(), &parsed("pid=7&contains=two")).unwrap();
    assert_eq!(by_pid.lines[0].msg, "[Voice] two");
    let outside = run(tmp.path(), &parsed("since=10m")).unwrap();
    assert_eq!(outside.returned, 0);
}

#[cfg(unix)]
#[test]
fn a_rotation_mid_scan_reads_the_rotated_file_once() {
    let tmp = tempfile::tempdir().unwrap();
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[line("2026-11-12T11:30:00.000Z", 7, "Engine", "only once")],
    );
    std::fs::hard_link(
        tmp.path().join(writer::FILE_NAME),
        tmp.path().join(writer::LEGACY_ROTATED_FILE_NAME),
    )
    .unwrap();
    let result = run(tmp.path(), &parsed("")).unwrap();
    let msgs: Vec<&str> = result.lines.iter().map(|r| r.msg.as_str()).collect();
    assert_eq!(msgs, ["only once"]);
}

#[test]
fn byte_limit_keeps_the_newest_lines_that_fit() {
    let tmp = tempfile::tempdir().unwrap();
    let lines: Vec<String> = (0..10)
        .map(|i| {
            line(
                &format!("2026-11-12T11:3{i}:00.000Z"),
                7,
                "E",
                &format!("{i}{}", "x".repeat(200)),
            )
        })
        .collect();
    segment(tmp.path(), writer::FILE_NAME, &lines);
    let result = run(tmp.path(), &parsed("byte_limit=700")).unwrap();
    assert!(result.byte_size <= 700, "{}", result.byte_size);
    assert!(result.truncated);
    assert_eq!(result.returned + result.earlier_matches, 10);
    assert!(result.lines.last().unwrap().msg.starts_with('9'));
}

#[test]
fn an_empty_window_before_retention_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[line("2026-11-12T11:59:00.000Z", 7, "E", "late")],
    );
    let result = run(tmp.path(), &parsed("since=2h&until=90m")).unwrap();
    assert_eq!(result.returned, 0);
    assert!(result.hint.unwrap().contains("oldest retained"));
}

#[cfg(unix)]
#[test]
fn the_reader_refuses_a_symlinked_dir_or_segment() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    segment(
        &outside,
        writer::FILE_NAME,
        &[line("2026-11-12T11:30:00.000Z", 7, "E", "outside secret")],
    );
    let linked_dir = tmp.path().join("linked-dir");
    std::os::unix::fs::symlink(&outside, &linked_dir).unwrap();
    assert!(run(&linked_dir, &parsed("")).is_err());

    let real_dir = tmp.path().join("real-dir");
    std::fs::create_dir(&real_dir).unwrap();
    std::os::unix::fs::symlink(
        outside.join(writer::FILE_NAME),
        real_dir.join(writer::FILE_NAME),
    )
    .unwrap();
    assert!(run(&real_dir, &parsed("")).is_err());
}

#[test]
fn a_missing_dir_is_an_error_and_an_empty_dir_is_an_empty_log() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(run(&tmp.path().join("absent"), &parsed("")).is_err());
    let result = run(tmp.path(), &parsed("")).unwrap();
    assert_eq!((result.returned, result.coverage_starts_at), (0, None));
}

#[test]
fn every_secret_class_is_masked_in_the_file_and_the_answer() {
    sanitize::register_secret_values(["registered-known-credential".to_string()]);
    let classes = [
        ("known value", "registered-known-credential"),
        ("token shape", GH_TOKEN),
        ("postgres password", "postgres://u:pgsecretpw@h/d"),
        ("bearer value", "Bearer opaque.bearer.value"),
        ("secret pair", "client_secret=opaque-pair-value"),
        (
            "url query",
            "https://x.example/p?private=opaque-query-value",
        ),
    ];
    let tmp = tempfile::tempdir().unwrap();
    let (sink, rx, dropped) = writer::channel(16);
    for (class, text) in classes {
        sink.record("Engine", format!("{class}: {text}"));
    }
    drop(sink);
    writer::drain(rx, writer::Segments::open(tmp.path()).unwrap(), &dropped);
    let file = std::fs::read_to_string(tmp.path().join(writer::FILE_NAME)).unwrap();
    let answer =
        serde_json::to_string(&run(tmp.path(), &parse(None, Utc::now()).unwrap()).unwrap())
            .unwrap();
    for planted in [
        "registered-known-credential",
        "Ab3dEf6hIj9kLm2nOp5qRs8tUv1wXy4zAb7d",
        "pgsecretpw",
        "opaque.bearer.value",
        "opaque-pair-value",
        "opaque-query-value",
    ] {
        assert!(
            !file.contains(planted),
            "{planted} reached the file: {file}"
        );
        assert!(
            !answer.contains(planted),
            "{planted} reached the answer: {answer}"
        );
    }
    assert!(answer.contains("\"returned\":6"), "{answer}");
}

#[test]
fn partial_history_warns_with_matches_and_combines_budget_warnings() {
    let tmp = tempfile::tempdir().unwrap();
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[
            line("2026-11-12T11:30:00.000Z", 7, "E", "first"),
            line("2026-11-12T11:31:00.000Z", 7, "E", "second"),
        ],
    );
    let partial = run(tmp.path(), &parsed("since=2h")).unwrap();
    assert_eq!(partial.returned, 2);
    assert!(partial.hint.unwrap().contains("oldest retained"));
    let limited = run(tmp.path(), &parsed("since=2h&limit=1")).unwrap();
    let hint = limited.hint.unwrap();
    assert!(hint.contains("oldest retained") && hint.contains("limit"));
    let bytes = run(tmp.path(), &parsed("since=2h&byte_limit=1")).unwrap();
    let hint = bytes.hint.unwrap();
    assert!(hint.contains("oldest retained") && hint.contains("byte_limit"));
    assert!(!hint.contains("no match"));
    let covered = run(tmp.path(), &parsed("since=20m")).unwrap();
    assert!(covered.hint.is_none());
}

#[test]
fn typed_records_keep_the_existing_query_wire_shape() {
    let tmp = tempfile::tempdir().unwrap();
    let stored = serde_json::json!({
        "ts": "2026-11-12T11:30:00.000Z", "pid": 7, "label": "Engine",
        "msg": "typed visible", "line": lucidos_diagnostic_log::line!("typed {}", 3)
    });
    segment(tmp.path(), writer::FILE_NAME, &[stored.to_string()]);
    let result = run(tmp.path(), &parsed("")).unwrap();
    let wire = serde_json::to_value(&result.lines[0]).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({
            "ts": "2026-11-12T11:30:00.000Z", "pid": 7, "label": "Engine", "msg": "typed 3", "source": "engine"
        })
    );
}

#[test]
fn merging_three_sources_orders_utc_times_and_reapplies_the_line_limit() {
    let q = parsed("limit=3");
    let tmp = tempfile::tempdir().unwrap();
    let sources = [
        (Source::Engine, "2026-11-12T11:47:00Z", "engine"),
        (Source::Gateway, "2026-11-12T12:46:00+01:00", "gateway"),
        (Source::Client, "2026-11-12T11:48:00Z", "client"),
    ];
    let results = sources.into_iter().map(|(source, ts, msg)| {
        segment(
            tmp.path(),
            writer::FILE_NAME,
            &[
                line("2026-11-12T11:30:00Z", 7, "Test", "older"),
                line(ts, 7, "Test", msg),
            ],
        );
        super::run(tmp.path(), &q, source).unwrap()
    });
    let answer = merge(&q, results);
    let msgs: Vec<_> = answer.lines.iter().map(|line| line.msg.as_str()).collect();
    assert_eq!(msgs, ["gateway", "engine", "client"]);
    assert_eq!(answer.earlier_matches, 3);
    assert_eq!(answer.sources.len(), 3);
}

#[test]
fn a_merged_byte_budget_keeps_a_suffix_even_when_a_source_could_not_return_its_newest_line() {
    let q = parsed("byte_limit=240");
    let tmp = tempfile::tempdir().unwrap();
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[line("2026-11-12T11:40:00Z", 7, "Test", &"x".repeat(300))],
    );
    let gateway = super::run(tmp.path(), &q, Source::Gateway).unwrap();
    assert!(gateway.lines.is_empty());
    let gateway = serde_json::from_slice(&serde_json::to_vec(&gateway).unwrap()).unwrap();
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[
            line("2026-11-12T11:30:00Z", 7, "Test", "old engine"),
            line("2026-11-12T11:50:00Z", 7, "Test", "new engine"),
        ],
    );
    let engine = super::run(tmp.path(), &q, Source::Engine).unwrap();
    assert_eq!(engine.returned, 2);
    let answer = merge(&q, [engine, gateway]);
    assert_eq!(answer.returned, 1);
    assert_eq!(answer.lines[0].msg, "new engine");
    assert_eq!(answer.earlier_matches, 2);
    assert!(answer.truncated);
    assert!(answer.byte_size <= 240);
}

fn at(ts: &str) -> DateTime<Utc> {
    ts.parse().unwrap()
}

fn stamp(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

const BULK_MSG_BYTES: usize = 100 * 1024;

/// A segment of `count` lines of about 100 KB each, one second apart.
fn bulk(dir: &Path, name: &str, from: DateTime<Utc>, count: usize, msg: &str) {
    let padding = "x".repeat(BULK_MSG_BYTES);
    let lines: Vec<String> = (0..count)
        .map(|i| {
            let ts = stamp(from + Duration::seconds(i as i64));
            line(&ts, 7, "Bulk", &format!("{msg} {i} {padding}"))
        })
        .collect();
    segment(dir, name, &lines);
}

fn rotated(seq: u64, first: DateTime<Utc>, last: DateTime<Utc>) -> String {
    writer::rotated_name(seq, first, last)
}

const LINES_PER_FULL_SEGMENT: usize = (writer::SEGMENT_MAX_BYTES as usize) / (BULK_MSG_BYTES + 200);

#[test]
fn a_broad_scan_reads_at_most_the_budget_and_keeps_the_newest_matches() {
    let tmp = tempfile::tempdir().unwrap();
    let count = LINES_PER_FULL_SEGMENT;
    for seq in 1..=4u64 {
        let from = now() - Duration::minutes(50) + Duration::minutes(10 * seq as i64);
        let last = from + Duration::seconds(count as i64 - 1);
        bulk(tmp.path(), &rotated(seq, from, last), from, count, "filler");
    }
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[line("2026-11-12T11:59:00.000Z", 7, "E", "newest known")],
    );
    let window = Window {
        since: now() - Duration::hours(1),
        until: now(),
        retained_from: now() - writer::RETENTION,
    };
    let mut seen = 0;
    let outcome = segment_scan::scan(tmp.path(), &window, SCAN_BUDGET_BYTES, |_| {
        seen += 1;
        ControlFlow::Continue(())
    })
    .unwrap();
    assert!(
        outcome.scanned_bytes <= SCAN_BUDGET_BYTES,
        "{}",
        outcome.scanned_bytes
    );
    assert!(seen > count, "the scan read past one segment: {seen}");

    let q = parsed(&format!("limit={MAX_LIMIT}&byte_limit={MAX_BYTE_LIMIT}"));
    let result = run(tmp.path(), &q).unwrap();
    assert_eq!(result.lines.last().unwrap().msg, "newest known");
    assert!(result.truncated);
    let from = result.partial_sources[&Source::Engine];
    assert_eq!(
        stamp(from),
        stamp(now() - Duration::minutes(30) + Duration::seconds(count as i64 - 1))
    );
}

#[test]
fn a_broad_query_over_many_segments_returns_the_newest_and_counts_the_rest() {
    let tmp = tempfile::tempdir().unwrap();
    for seq in 1..=5u64 {
        let first = now() - Duration::minutes(50) + Duration::minutes(5 * seq as i64);
        let lines: Vec<String> = (0..3)
            .map(|i| {
                line(
                    &stamp(first + Duration::seconds(i)),
                    7,
                    "E",
                    &format!("old {seq}.{i}"),
                )
            })
            .collect();
        segment(
            tmp.path(),
            &rotated(seq, first, first + Duration::seconds(2)),
            &lines,
        );
    }
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[
            line("2026-11-12T11:58:00.000Z", 7, "E", "recent one"),
            line("2026-11-12T11:59:00.000Z", 7, "E", "recent known"),
        ],
    );
    let result = run(tmp.path(), &parsed("limit=3")).unwrap();
    let msgs: Vec<&str> = result.lines.iter().map(|l| l.msg.as_str()).collect();
    assert_eq!(msgs, ["old 5.2", "recent one", "recent known"]);
    assert_eq!(result.earlier_matches, 14);
    assert!(!result.truncated);
}

#[test]
fn a_rotation_between_listing_and_open_still_finds_the_renamed_match() {
    let tmp = tempfile::tempdir().unwrap();
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[line(
            "2026-11-12T11:30:00.000Z",
            7,
            "E",
            "moved by rotation",
        )],
    );
    let dir = tmp.path().to_path_buf();
    segment_scan::AFTER_FIRST_LISTING.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let ts = at("2026-11-12T11:30:00Z");
            std::fs::rename(dir.join(writer::FILE_NAME), dir.join(rotated(1, ts, ts))).unwrap();
            segment(&dir, writer::FILE_NAME, &[]);
        }));
    });
    let result = run(tmp.path(), &parsed("")).unwrap();
    let msgs: Vec<&str> = result.lines.iter().map(|l| l.msg.as_str()).collect();
    assert_eq!(msgs, ["moved by rotation"]);
    assert!(result.partial_sources.is_empty());
}

#[test]
fn a_rotation_after_the_last_opens_is_read_or_left_out_of_coverage() {
    let tmp = tempfile::tempdir().unwrap();
    let before = at("2026-11-12T11:30:00Z");
    let after = at("2026-11-12T11:45:00Z");
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[line(&stamp(before), 7, "E", "before the last rotation")],
    );
    let dir = tmp.path().to_path_buf();
    segment_scan::AFTER_OPENING.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |attempt| {
            let seq = attempt as u64;
            if attempt < segment_scan::LAST_LISTING_ATTEMPT {
                let old = now() - Duration::hours(3);
                segment(&dir, &rotated(seq, old, old), &[]);
                return;
            }
            std::fs::rename(
                dir.join(writer::FILE_NAME),
                dir.join(rotated(seq, before, before)),
            )
            .unwrap();
            segment(
                &dir,
                writer::FILE_NAME,
                &[line(&stamp(after), 7, "E", "after the last rotation")],
            );
        }));
    });
    let result = run(tmp.path(), &parsed("")).unwrap();
    let msgs: Vec<&str> = result.lines.iter().map(|l| l.msg.as_str()).collect();
    assert!(msgs.contains(&"before the last rotation"), "{msgs:?}");
    let covered_from = result.partial_sources.get(&Source::Engine);
    assert!(
        msgs.contains(&"after the last rotation") || covered_from.is_some_and(|from| *from > after),
        "claimed coverage from {covered_from:?} without reading {msgs:?}"
    );
}

#[test]
fn a_window_six_days_back_finds_its_match_behind_newer_history() {
    let tmp = tempfile::tempdir().unwrap();
    let old = now() - Duration::days(6);
    segment(
        tmp.path(),
        &rotated(1, old, old),
        &[line(&stamp(old), 7, "E", "six days back")],
    );
    let count = LINES_PER_FULL_SEGMENT;
    for seq in 2..=4u64 {
        let from = now() - Duration::hours(10) + Duration::hours(2 * seq as i64);
        let last = from + Duration::seconds(count as i64 - 1);
        bulk(tmp.path(), &rotated(seq, from, last), from, count, "filler");
    }
    let since = urlencoding::encode(&stamp(old - Duration::hours(1))).into_owned();
    let until = urlencoding::encode(&stamp(old + Duration::hours(1))).into_owned();
    let result = run(tmp.path(), &parsed(&format!("since={since}&until={until}"))).unwrap();
    let msgs: Vec<&str> = result.lines.iter().map(|l| l.msg.as_str()).collect();
    assert_eq!(msgs, ["six days back"]);
    assert!(result.partial_sources.is_empty());
}

#[test]
fn readers_drop_lines_past_retention_in_a_straddling_segment() {
    let tmp = tempfile::tempdir().unwrap();
    let expired = now() - Duration::days(8);
    let fresh = now() - Duration::days(1);
    segment(
        tmp.path(),
        &rotated(1, expired, fresh),
        &[
            line(&stamp(expired), 7, "E", "expired"),
            line(&stamp(fresh), 7, "E", "fresh"),
        ],
    );
    let result = run(tmp.path(), &parsed("since=7d")).unwrap();
    let msgs: Vec<&str> = result.lines.iter().map(|l| l.msg.as_str()).collect();
    assert_eq!(msgs, ["fresh"]);
    assert_eq!(result.coverage_starts_at, Some(fresh.to_rfc3339()));
}

#[test]
fn a_record_stamped_before_a_rotation_but_written_after_is_found() {
    let tmp = tempfile::tempdir().unwrap();
    let stamped = at("2026-11-12T11:00:00Z");
    let rotated_at = at("2026-11-12T11:10:00Z");
    let mut segments = writer::Segments::open_with_clock(tmp.path(), Arc::new(now)).unwrap();
    let write = |segments: &mut writer::Segments, ts: DateTime<Utc>, msg: &str| {
        segments
            .append(
                format!("{}\n", line(&stamp(ts), 7, "E", msg)).as_bytes(),
                ts,
            )
            .unwrap();
    };
    write(&mut segments, rotated_at, "before rotation");
    let full = writer::SEGMENT_MAX_BYTES as usize;
    segments.append(&vec![b'\n'; full], rotated_at).unwrap();
    write(&mut segments, stamped, "late writer");
    write(&mut segments, at("2026-11-12T11:20:00Z"), "after");
    segments.append(&vec![b'\n'; full], rotated_at).unwrap();
    assert!(writer::list_segments(tmp.path()).unwrap().len() >= 3);
    let result = run(
        tmp.path(),
        &parsed("since=2h&until=2026-11-12T11%3A05%3A00Z"),
    )
    .unwrap();
    let msgs: Vec<&str> = result.lines.iter().map(|l| l.msg.as_str()).collect();
    assert_eq!(msgs, ["late writer"]);
}

#[test]
fn a_reopened_writer_keeps_earlier_records_findable_by_window() {
    let tmp = tempfile::tempdir().unwrap();
    let before = at("2026-11-12T10:00:00Z");
    {
        let mut segments = writer::Segments::open_with_clock(tmp.path(), Arc::new(now)).unwrap();
        let bytes = format!("{}\n", line(&stamp(before), 7, "E", "before reopen"));
        segments.append(bytes.as_bytes(), before).unwrap();
    }
    let after = at("2026-11-12T11:30:00Z");
    let mut segments = writer::Segments::open_with_clock(tmp.path(), Arc::new(now)).unwrap();
    let bytes = format!("{}\n", line(&stamp(after), 7, "E", "after reopen"));
    segments.append(bytes.as_bytes(), after).unwrap();
    segments
        .append(&vec![b'\n'; writer::SEGMENT_MAX_BYTES as usize], after)
        .unwrap();
    let rotated = &writer::list_segments(tmp.path()).unwrap()[0];
    assert_eq!(rotated.first, Some(before));
    let result = run(
        tmp.path(),
        &parsed("since=3h&until=2026-11-12T10%3A30%3A00Z"),
    )
    .unwrap();
    let msgs: Vec<&str> = result.lines.iter().map(|l| l.msg.as_str()).collect();
    assert_eq!(msgs, ["before reopen"]);
}

/// Segments with overlapping spans, newest written last. The budget holds
/// the active file and one rotated segment.
fn overlapping_segments(dir: &Path) -> DateTime<Utc> {
    let t = |minute: i64| now() - Duration::minutes(60 - minute);
    segment(
        dir,
        &rotated(1, t(1), t(7)),
        &[
            line(&stamp(t(1)), 7, "E", "match one"),
            line(&stamp(t(7)), 7, "E", "match seven"),
        ],
    );
    segment(
        dir,
        &rotated(2, t(6), t(8)),
        &[
            line(&stamp(t(6)), 7, "E", "match six"),
            line(&stamp(t(8)), 7, "E", "match eight"),
        ],
    );
    segment(
        dir,
        &rotated(3, t(5), t(9)),
        &[
            line(&stamp(t(5)), 7, "E", "match five"),
            line(&stamp(t(9)), 7, "E", "match nine"),
        ],
    );
    segment(
        dir,
        writer::FILE_NAME,
        &[line(&stamp(t(10)), 7, "E", "match ten")],
    );
    t(8)
}

fn segment_bytes(dir: &Path, names: &[&str]) -> u64 {
    names
        .iter()
        .map(|name| std::fs::metadata(dir.join(name)).unwrap().len())
        .sum()
}

#[test]
fn a_budget_cut_across_overlapping_spans_claims_only_what_it_scanned() {
    let tmp = tempfile::tempdir().unwrap();
    let newest_skipped = overlapping_segments(tmp.path());
    let listed = writer::list_segments(tmp.path()).unwrap();
    let budget = segment_bytes(tmp.path(), &[writer::FILE_NAME, &listed[2].name]);
    let result = run_with_budget(
        tmp.path(),
        &parsed("contains=match"),
        Source::Engine,
        budget,
    )
    .unwrap();
    let from = result.partial_sources[&Source::Engine];
    assert_eq!(from, newest_skipped);
    for skipped in ["match one", "match seven", "match six", "match eight"] {
        assert!(result.lines.iter().all(|l| l.msg != skipped), "{skipped}");
    }
    let msgs: Vec<&str> = result.lines.iter().map(|l| l.msg.as_str()).collect();
    assert_eq!(msgs, ["match five", "match nine", "match ten"]);
    assert!(result.truncated);
    assert_eq!(result.coverage_starts_at, Some(from.to_rfc3339()));
    assert!(!result.hint.unwrap().contains("no match"));
}

fn budget_stopped(dir: &Path, q: &Query, source: Source) -> QueryResult {
    std::fs::create_dir_all(dir).unwrap();
    overlapping_segments(dir);
    let listed = writer::list_segments(dir).unwrap();
    let budget = segment_bytes(dir, &[writer::FILE_NAME, &listed[2].name]);
    run_with_budget(dir, q, source, budget).unwrap()
}

fn over_the_wire(result: &QueryResult) -> QueryResult {
    serde_json::from_slice(&serde_json::to_vec(result).unwrap()).unwrap()
}

#[test]
fn an_engine_that_knows_only_byte_cut_still_reads_a_budget_stop_as_truncated() {
    let tmp = tempfile::tempdir().unwrap();
    let q = parsed("contains=match");
    let stopped = budget_stopped(tmp.path(), &q, Source::Gateway);
    let mut wire = serde_json::to_value(&stopped).unwrap();
    assert_eq!(
        wire["byte_cut"][0].as_str().map(at),
        Some(stopped.partial_sources[&Source::Gateway])
    );
    let object = wire.as_object_mut().unwrap();
    object.remove("partial_sources");
    object.remove("real_byte_cut");
    let old_reader: QueryResult = serde_json::from_value(wire).unwrap();
    let merged = merge(&q, [old_reader]);
    assert!(merged.truncated);
}

#[test]
fn both_hops_keep_a_complete_source_and_drop_only_below_the_real_byte_cut() {
    let tmp = tempfile::tempdir().unwrap();
    let q = parsed("contains=match");
    let client = budget_stopped(&tmp.path().join("client-dir"), &q, Source::Client);
    let budget_cut = client.partial_sources[&Source::Client];

    let gateway_dir = tmp.path().join("gateway-dir");
    std::fs::create_dir(&gateway_dir).unwrap();
    let gateway_lines: Vec<String> = (0..6)
        .map(|i| {
            let ts = stamp(now() - Duration::minutes(59) + Duration::minutes(i));
            line(
                &ts,
                7,
                "E",
                &format!("match gateway {i} {}", "y".repeat(100)),
            )
        })
        .collect();
    segment(&gateway_dir, writer::FILE_NAME, &gateway_lines);
    let tight = parsed("contains=match&byte_limit=400");
    let gateway = super::run(&gateway_dir, &tight, Source::Gateway).unwrap();
    let real_cut = gateway.real_byte_cut.unwrap();
    assert!(
        real_cut.0 < budget_cut,
        "the real cut is older than the budget cut"
    );

    let engine_dir = tmp.path().join("engine-dir");
    std::fs::create_dir(&engine_dir).unwrap();
    let below_real_cut = real_cut.0 - Duration::seconds(30);
    let between_cuts = real_cut.0 + (budget_cut - real_cut.0) / 2;
    segment(
        &engine_dir,
        writer::FILE_NAME,
        &[
            line(
                &stamp(below_real_cut),
                7,
                "E",
                "match engine below real cut",
            ),
            line(
                &stamp(between_cuts),
                7,
                "E",
                "match engine older than budget cut",
            ),
        ],
    );
    let engine = super::run(&engine_dir, &q, Source::Engine).unwrap();

    let gateway_hop = over_the_wire(&merge(&q, [gateway, client]));
    assert_eq!(gateway_hop.partial_sources[&Source::Client], budget_cut);
    let answer = merge(&q, [engine, gateway_hop]).into_public();
    let msgs: Vec<&str> = answer.lines.iter().map(|l| l.msg.as_str()).collect();
    assert!(
        msgs.contains(&"match engine older than budget cut"),
        "{msgs:?}"
    );
    assert!(!msgs.contains(&"match engine below real cut"), "{msgs:?}");
    assert!(answer.truncated);
    assert_eq!(answer.partial_sources[&Source::Client], budget_cut);
    let public = serde_json::to_value(&answer).unwrap();
    assert!(public.get("byte_cut").is_none() && public.get("real_byte_cut").is_none());
}

#[test]
fn a_complete_gateway_and_a_budget_stopped_engine_with_no_match_read_as_truncated() {
    let tmp = tempfile::tempdir().unwrap();
    let q = parsed("contains=absent");
    let engine = budget_stopped(tmp.path(), &q, Source::Engine);
    let gateway = QueryResult {
        sources: BTreeMap::from([(Source::Gateway, SourceStatus::Ok)]),
        ..QueryResult::unavailable(Source::Gateway, SourceStatus::Ok)
    };
    let answer = merge(&q, [engine, over_the_wire(&gateway)]).into_public();
    assert!(answer.lines.is_empty());
    assert!(answer.truncated);
    assert!(answer.partial_sources.contains_key(&Source::Engine));
    assert!(!answer.hint.unwrap_or_default().contains("no match"));
}

#[test]
fn an_older_gateway_reply_without_the_new_fields_still_parses() {
    let reply = serde_json::json!({
        "lines": [{ "ts": "2026-11-12T11:30:00Z", "pid": 7, "label": "E", "msg": "old", "source": "gateway" }],
        "returned": 1,
        "earlier_matches": 0,
        "truncated": false,
        "byte_size": 60,
        "coverage_starts_at": "2026-11-12T11:00:00+00:00",
        "hint": null,
        "sources": { "gateway": "ok" },
    });
    let parsed_reply: QueryResult = serde_json::from_value(reply).unwrap();
    assert!(parsed_reply.partial_sources.is_empty());
    let answer = merge(&parsed(""), [parsed_reply]);
    assert_eq!(answer.returned, 1);
    assert!(!answer.truncated);
}

#[test]
fn merged_coverage_starts_at_the_newest_per_source_start() {
    let tmp = tempfile::tempdir().unwrap();
    let q = parsed("since=2h");
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[line("2026-11-12T10:10:00Z", 7, "E", "early")],
    );
    let engine = super::run(tmp.path(), &q, Source::Engine).unwrap();
    segment(
        tmp.path(),
        writer::FILE_NAME,
        &[line("2026-11-12T11:40:00Z", 7, "E", "late")],
    );
    let gateway = super::run(tmp.path(), &q, Source::Gateway).unwrap();
    let answer = merge(&q, [engine, gateway]);
    assert_eq!(
        answer.coverage_starts_at.as_deref(),
        Some("2026-11-12T11:40:00+00:00")
    );
    assert!(answer.hint.unwrap().contains("partial history"));
}
