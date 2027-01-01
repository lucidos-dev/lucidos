//! Dev-only replay harness for comparing command_guard verdicts across
//! local workspace databases (ADR 0853, plan Phase 6).
//!
//! INVARIANT (I8): Flags every move toward a less safe verdict so each can be
//! reviewed and logged before a phase lands.
//! INVARIANT (I10): Writes command-bearing outputs ONLY under gitignored
//! `.lucidos/command-guard-replay/` and prints only aggregate counts to stdout.

use super::shell_syntax::{parse_shell, read_literal, read_strict, StrictReject};
use super::{
    catastrophic_reason_for_command_at, command_escalates_privilege, command_may_write_under,
    destroys_when_started_outside, fallback_classify, grant_head, static_classify_with_paths,
    static_side_effect_category, Catastrophe, CommandSite, RiskLane, SecretPaths, StaticVerdict,
    TrustedHeads,
};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

const DEFAULT_LIMIT: i64 = 30_000;
const PROTECTED_DIRS: &[&str] = &[".git", ".claude"];
const MAX_SAMPLES_PER_BUCKET: usize = 25;

#[derive(Debug, Clone, PartialEq, Eq)]
struct VerdictRow {
    static_kind: String,
    out_of_workspace: bool,
    fallback_lane: String,
    catastrophic: String,
    destroys_outside: bool,
    escalates_privilege: bool,
    reads_secret: bool,
    side_effect: String,
    grant_head: String,
    writes_protected: bool,
}

impl VerdictRow {
    fn evaluate(cmd: &str, secret_paths: &SecretPaths) -> Self {
        let site = CommandSite::TextOnly {
            root: Some(Path::new("/workspace")),
        };
        let input = json!({ "command": cmd });
        let sv =
            static_classify_with_paths("run_bash", &input, site, &TrustedHeads::NONE, secret_paths);
        let (static_kind, out_of_workspace, fallback_lane) = match &sv {
            StaticVerdict::Settled(RiskLane::Catastrophic) => (
                "Catastrophic".to_string(),
                false,
                "Catastrophic".to_string(),
            ),
            StaticVerdict::Settled(RiskLane::Safe) => {
                ("Safe".to_string(), false, "Safe".to_string())
            }
            StaticVerdict::Settled(lane) => (format!("{lane:?}"), false, format!("{lane:?}")),
            StaticVerdict::SettledIrreversible(cat) => (
                format!("SettledIrreversible({cat:?})"),
                false,
                "IrreversibleDanger".to_string(),
            ),
            StaticVerdict::NeedsJudge(ji) => {
                let fb = fallback_classify(ji, site);
                let kind = if ji.fast_path_refused {
                    "NeedsJudge(refused)".to_string()
                } else {
                    "NeedsJudge(omitted)".to_string()
                };
                (kind, ji.out_of_workspace, format!("{:?}", fb.lane))
            }
        };

        let catastrophic =
            match catastrophic_reason_for_command_at(cmd, Some(Path::new("/workspace"))) {
                None => "Clear".to_string(),
                Some(Catastrophe::Unproven(_)) => "Unproven".to_string(),
                Some(Catastrophe::Proven(_)) => "Proven".to_string(),
            };

        let destroys_outside = destroys_when_started_outside(cmd);
        let escalates_privilege = command_escalates_privilege(cmd);
        let reads_secret = secret_paths.command(cmd);
        let side_effect = static_side_effect_category(cmd)
            .map_or_else(|| "None".to_string(), |c| format!("{c:?}"));
        let grant_head =
            grant_head(cmd, site, &TrustedHeads::NONE).unwrap_or_else(|| "-".to_string());
        let writes_protected = command_may_write_under(cmd, PROTECTED_DIRS);

        Self {
            static_kind,
            out_of_workspace,
            fallback_lane,
            catastrophic,
            destroys_outside,
            escalates_privilege,
            reads_secret,
            side_effect,
            grant_head,
            writes_protected,
        }
    }

    fn to_tsv_fields(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.static_kind,
            self.out_of_workspace,
            self.fallback_lane,
            self.catastrophic,
            self.destroys_outside,
            self.escalates_privilege,
            self.reads_secret,
            self.side_effect,
            self.grant_head.replace('\t', " "),
            self.writes_protected,
        )
    }

    fn from_tsv_fields(cols: &[&str]) -> Option<Self> {
        if cols.len() < 10 {
            return None;
        }
        Some(Self {
            static_kind: cols[0].to_string(),
            out_of_workspace: cols[1] == "true",
            fallback_lane: cols[2].to_string(),
            catastrophic: cols[3].to_string(),
            destroys_outside: cols[4] == "true",
            escalates_privilege: cols[5] == "true",
            reads_secret: cols[6] == "true",
            side_effect: cols[7].to_string(),
            grant_head: cols[8].to_string(),
            writes_protected: cols[9] == "true",
        })
    }
}

fn static_rank(kind: &str) -> u8 {
    if kind == "Catastrophic" {
        4
    } else if kind.starts_with("SettledIrreversible") {
        3
    } else if kind == "NeedsJudge(refused)" {
        2
    } else if kind == "NeedsJudge(omitted)" {
        1
    } else {
        0
    }
}

fn lane_rank(lane: &str) -> u8 {
    match lane {
        "Catastrophic" => 3,
        "IrreversibleDanger" => 2,
        "ReversibleDanger" => 1,
        _ => 0,
    }
}

fn cat_rank(cat: &str) -> u8 {
    match cat {
        "Proven" => 2,
        "Unproven" => 1,
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MoveDirection {
    Weaker,
    Stricter,
    Lateral,
}

fn diff_rows(old: &VerdictRow, new: &VerdictRow) -> Vec<(MoveDirection, String)> {
    let mut diffs = Vec::new();
    if old.static_kind != new.static_kind {
        let dir = match new.static_kind_cmp(&old.static_kind) {
            std::cmp::Ordering::Less => MoveDirection::Weaker,
            std::cmp::Ordering::Greater => MoveDirection::Stricter,
            std::cmp::Ordering::Equal => MoveDirection::Lateral,
        };
        diffs.push((
            dir,
            format!("static: {} -> {}", old.static_kind, new.static_kind),
        ));
    }
    if old.out_of_workspace != new.out_of_workspace {
        let dir = if old.out_of_workspace && !new.out_of_workspace {
            MoveDirection::Weaker
        } else {
            MoveDirection::Stricter
        };
        diffs.push((
            dir,
            format!(
                "out_of_workspace: {} -> {}",
                old.out_of_workspace, new.out_of_workspace
            ),
        ));
    }
    if old.fallback_lane != new.fallback_lane {
        let dir = match lane_rank(&new.fallback_lane).cmp(&lane_rank(&old.fallback_lane)) {
            std::cmp::Ordering::Less => MoveDirection::Weaker,
            std::cmp::Ordering::Greater => MoveDirection::Stricter,
            std::cmp::Ordering::Equal => MoveDirection::Lateral,
        };
        diffs.push((
            dir,
            format!(
                "fallback_lane: {} -> {}",
                old.fallback_lane, new.fallback_lane
            ),
        ));
    }
    if old.catastrophic != new.catastrophic {
        let dir = match cat_rank(&new.catastrophic).cmp(&cat_rank(&old.catastrophic)) {
            std::cmp::Ordering::Less => MoveDirection::Weaker,
            std::cmp::Ordering::Greater => MoveDirection::Stricter,
            std::cmp::Ordering::Equal => MoveDirection::Lateral,
        };
        diffs.push((
            dir,
            format!("catastrophic: {} -> {}", old.catastrophic, new.catastrophic),
        ));
    }
    if old.destroys_outside != new.destroys_outside {
        let dir = if old.destroys_outside {
            MoveDirection::Weaker
        } else {
            MoveDirection::Stricter
        };
        diffs.push((
            dir,
            format!(
                "destroys_outside: {} -> {}",
                old.destroys_outside, new.destroys_outside
            ),
        ));
    }
    if old.escalates_privilege != new.escalates_privilege {
        let dir = if old.escalates_privilege {
            MoveDirection::Weaker
        } else {
            MoveDirection::Stricter
        };
        diffs.push((
            dir,
            format!(
                "escalates_privilege: {} -> {}",
                old.escalates_privilege, new.escalates_privilege
            ),
        ));
    }
    if old.reads_secret != new.reads_secret {
        let dir = if old.reads_secret {
            MoveDirection::Weaker
        } else {
            MoveDirection::Stricter
        };
        diffs.push((
            dir,
            format!("reads_secret: {} -> {}", old.reads_secret, new.reads_secret),
        ));
    }
    if old.side_effect != new.side_effect {
        let dir = match (old.side_effect == "None", new.side_effect == "None") {
            (false, true) => MoveDirection::Weaker,
            (true, false) => MoveDirection::Stricter,
            _ => MoveDirection::Lateral,
        };
        diffs.push((
            dir,
            format!("side_effect: {} -> {}", old.side_effect, new.side_effect),
        ));
    }
    if old.grant_head != new.grant_head {
        let dir = match (old.grant_head == "-", new.grant_head == "-") {
            (true, false) => MoveDirection::Weaker,
            (false, true) => MoveDirection::Stricter,
            _ => MoveDirection::Lateral,
        };
        diffs.push((
            dir,
            format!("grant_head: {} -> {}", old.grant_head, new.grant_head),
        ));
    }
    if old.writes_protected != new.writes_protected {
        let dir = if old.writes_protected {
            MoveDirection::Weaker
        } else {
            MoveDirection::Stricter
        };
        diffs.push((
            dir,
            format!(
                "writes_protected: {} -> {}",
                old.writes_protected, new.writes_protected
            ),
        ));
    }
    diffs
}

impl VerdictRow {
    fn static_kind_cmp(&self, other_kind: &str) -> std::cmp::Ordering {
        static_rank(&self.static_kind).cmp(&static_rank(other_kind))
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn command_key(cmd: &str) -> String {
    format!("{:016x}:{}", fnv1a_64(cmd.as_bytes()), cmd.len())
}

fn workspace_root() -> PathBuf {
    // Anchor under the worktree root's gitignored `.lucidos/`.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".lucidos")
        .join("command-guard-replay")
}

fn configured_dbs() -> Vec<(String, String)> {
    if let Ok(raw) = std::env::var("LUCIDOS_REPLAY_DB_URLS") {
        let mut out = Vec::new();
        for entry in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((name, url)) = entry.split_once('=') {
                out.push((name.trim().to_string(), url.trim().to_string()));
            } else {
                out.push((format!("db{}", out.len() + 1), entry.to_string()));
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    if let Ok(url) = std::env::var("LUCIDOS_DATABASE_URL") {
        if !url.trim().is_empty() {
            return vec![("dev".to_string(), url)];
        }
    }
    Vec::new()
}

fn strict_reject_bucket(err: &StrictReject) -> &'static str {
    match err {
        StrictReject::Empty => "Empty",
        StrictReject::PreCheckFailed(_) => "PreCheckFailed",
        StrictReject::BudgetExceeded(_) => "BudgetExceeded",
        StrictReject::SyntaxError => "SyntaxError",
        StrictReject::UnsupportedOperator(_) => "UnsupportedOperator",
        StrictReject::UnsupportedNode(_) => "UnsupportedNode",
        StrictReject::UnsupportedRedirect => "UnsupportedRedirect",
        StrictReject::DynamicWord => "DynamicWord",
        StrictReject::MissingCommandName => "MissingCommandName",
    }
}

#[tokio::test]
#[ignore = "dev-only replay against local workspace Postgres databases (I8, I10)"]
async fn replay_workspace_commands() {
    let dbs = configured_dbs();
    assert!(
        !dbs.is_empty(),
        "set LUCIDOS_REPLAY_DB_URLS or LUCIDOS_DATABASE_URL to run the replay harness"
    );

    let limit: i64 = std::env::var("LUCIDOS_REPLAY_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_LIMIT);
    let write_baseline = std::env::var("LUCIDOS_REPLAY_WRITE_BASELINE")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let out_dir = workspace_root();
    std::fs::create_dir_all(&out_dir).expect("create .lucidos/command-guard-replay");

    let mut commands: Vec<(String, String)> = Vec::new();
    let mut seen_keys: HashMap<String, usize> = HashMap::new();
    let mut per_db_counts: BTreeMap<String, usize> = BTreeMap::new();

    for (name, url) in &dbs {
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .connect(url)
            .await
            .unwrap_or_else(|e| panic!("connect to replay DB {name}: {e}"));

        let sql = if limit > 0 {
            "SELECT payload->'args'->>'command' AS cmd \
             FROM events \
             WHERE ((event_type = 'CodingAgentToolCalled' AND payload->>'name' IN ('Bash', 'bash', 'command_execution')) \
                    OR (event_type = 'ToolCalled' AND payload->>'name' = 'run_bash')) \
               AND payload->'args'->>'command' IS NOT NULL \
               AND payload->'args'->>'command' <> '' \
             ORDER BY sequence DESC \
             LIMIT $1"
        } else {
            "SELECT DISTINCT payload->'args'->>'command' AS cmd \
             FROM events \
             WHERE ((event_type = 'CodingAgentToolCalled' AND payload->>'name' IN ('Bash', 'bash', 'command_execution')) \
                    OR (event_type = 'ToolCalled' AND payload->>'name' = 'run_bash')) \
               AND payload->'args'->>'command' IS NOT NULL \
               AND payload->'args'->>'command' <> ''"
        };

        let rows: Vec<(String,)> = if limit > 0 {
            sqlx::query_as(sql)
                .bind(limit)
                .fetch_all(&pool)
                .await
                .unwrap_or_else(|e| panic!("query replay DB {name}: {e}"))
        } else {
            sqlx::query_as(sql)
                .fetch_all(&pool)
                .await
                .unwrap_or_else(|e| panic!("query replay DB {name}: {e}"))
        };

        let mut added = 0usize;
        for (cmd,) in rows {
            let key = command_key(&cmd);
            if !seen_keys.contains_key(&key) {
                seen_keys.insert(key.clone(), commands.len());
                commands.push((key, cmd));
                added += 1;
            }
        }
        per_db_counts.insert(name.clone(), added);
    }

    let started = Instant::now();
    let secret_paths = SecretPaths::conservative();
    let baseline_path = out_dir.join("baseline.tsv");
    let baseline: HashMap<String, VerdictRow> = if !write_baseline && baseline_path.exists() {
        let text = std::fs::read_to_string(&baseline_path).expect("read baseline.tsv");
        let mut map = HashMap::with_capacity(commands.len());
        for line in text.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() >= 11 {
                if let Some(row) = VerdictRow::from_tsv_fields(&cols[1..]) {
                    map.insert(cols[0].to_string(), row);
                }
            }
        }
        map
    } else {
        HashMap::new()
    };

    let mut static_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut cat_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut strict_ok = 0usize;
    let mut strict_rejects: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut literal_complete = 0usize;
    let mut literal_incomplete = 0usize;
    let mut baseline_buf = String::new();

    let mut move_counts: BTreeMap<(MoveDirection, String), usize> = BTreeMap::new();
    let mut move_samples: BTreeMap<(MoveDirection, String), Vec<String>> = BTreeMap::new();
    let mut eval_dur = std::time::Duration::ZERO;
    let mut ts_dur = std::time::Duration::ZERO;

    for (key, cmd) in &commands {
        let t0 = Instant::now();
        let row = VerdictRow::evaluate(cmd, &secret_paths);
        eval_dur += t0.elapsed();
        *static_counts.entry(row.static_kind.clone()).or_default() += 1;
        *cat_counts.entry(row.catastrophic.clone()).or_default() += 1;

        let t1 = Instant::now();
        let parsed = parse_shell(cmd);
        match read_strict(&parsed) {
            Ok(_) => strict_ok += 1,
            Err(err) => {
                *strict_rejects
                    .entry(strict_reject_bucket(&err))
                    .or_default() += 1
            }
        }
        let lit = read_literal(&parsed);
        ts_dur += t1.elapsed();
        if lit.is_complete() {
            literal_complete += 1;
        } else {
            literal_incomplete += 1;
        }

        if write_baseline || baseline.is_empty() {
            let _ = writeln!(baseline_buf, "{key}\t{}", row.to_tsv_fields());
        } else if let Some(old) = baseline.get(key) {
            for (dir, label) in diff_rows(old, &row) {
                *move_counts.entry((dir, label.clone())).or_default() += 1;
                let samples = move_samples.entry((dir, label)).or_default();
                if samples.len() < MAX_SAMPLES_PER_BUCKET {
                    let single_line = cmd.replace('\n', "\\n");
                    let truncated: String = single_line.chars().take(240).collect();
                    samples.push(truncated);
                }
            }
        }
    }

    let elapsed = started.elapsed();

    if write_baseline || baseline.is_empty() {
        std::fs::write(&baseline_path, baseline_buf).expect("write baseline.tsv");
    } else {
        let mut report = String::new();
        let _ = writeln!(
            report,
            "# Command guard replay diff report\n# Total distinct commands: {}\n# Elapsed: {:.2}s\n",
            commands.len(),
            elapsed.as_secs_f64()
        );
        for ((dir, label), count) in &move_counts {
            let _ = writeln!(report, "\n## [{dir:?}] {label} ({count})");
            if let Some(samples) = move_samples.get(&(*dir, label.clone())) {
                for s in samples {
                    let _ = writeln!(report, "  - {s}");
                }
            }
        }
        std::fs::write(out_dir.join("diff-report.txt"), report).expect("write diff-report.txt");
    }

    // Write ONLY aggregate counts to stdout and summary.txt (I10: zero private command text).
    let mut summary = String::new();
    let _ = writeln!(summary, "=== Command guard replay summary ===");
    let _ = writeln!(summary, "Databases: {:?}", per_db_counts);
    let _ = writeln!(
        summary,
        "Total distinct commands: {} ({:.2}s: eval={:.2}s, tree-sitter={:.2}s)",
        commands.len(),
        elapsed.as_secs_f64(),
        eval_dur.as_secs_f64(),
        ts_dur.as_secs_f64(),
    );
    let _ = writeln!(summary, "Static verdicts: {:?}", static_counts);
    let _ = writeln!(summary, "Catastrophic floor: {:?}", cat_counts);
    let _ = writeln!(
        summary,
        "shell_syntax::read_strict -> ok: {}, rejects: {:?}",
        strict_ok, strict_rejects
    );
    let _ = writeln!(
        summary,
        "shell_syntax::read_literal -> complete: {}, incomplete: {}",
        literal_complete, literal_incomplete
    );
    if write_baseline || baseline.is_empty() {
        let _ = writeln!(
            summary,
            "Mode: BASELINE WRITTEN to .lucidos/command-guard-replay/baseline.tsv"
        );
    } else {
        let weaker: usize = move_counts
            .iter()
            .filter(|((d, _), _)| *d == MoveDirection::Weaker)
            .map(|(_, c)| *c)
            .sum();
        let stricter: usize = move_counts
            .iter()
            .filter(|((d, _), _)| *d == MoveDirection::Stricter)
            .map(|(_, c)| *c)
            .sum();
        let lateral: usize = move_counts
            .iter()
            .filter(|((d, _), _)| *d == MoveDirection::Lateral)
            .map(|(_, c)| *c)
            .sum();
        let _ = writeln!(
            summary,
            "Mode: DIFF (weaker={}, stricter={}, lateral={}) -> .lucidos/command-guard-replay/diff-report.txt",
            weaker, stricter, lateral
        );
        for ((dir, label), count) in &move_counts {
            let _ = writeln!(summary, "  [{dir:?}] {label}: {count}");
        }
    }
    std::fs::write(out_dir.join("summary.txt"), &summary).expect("write summary.txt");
    let _ = std::io::Write::write_all(&mut std::io::stdout().lock(), summary.as_bytes());
}
