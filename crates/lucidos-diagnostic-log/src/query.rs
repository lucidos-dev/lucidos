use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use super::segment_scan::{self, Item, RecordKey, Window, SCAN_BUDGET_BYTES};
use super::writer::{self, Record};
use super::{sanitize, Destination};

pub const DEFAULT_SINCE: Duration = Duration::hours(1);
pub const MAX_WINDOW: Duration = Duration::days(7);
pub const MAX_CONTAINS: usize = 4;
pub const MAX_FILTER_BYTES: usize = 256;
pub const REGEX_SIZE_LIMIT: usize = 1024 * 1024;
pub const MAX_LABEL_BYTES: usize = 64;
pub const DEFAULT_LIMIT: usize = 200;
pub const MAX_LIMIT: usize = 2000;
pub const DEFAULT_BYTE_LIMIT: usize = 64 * 1024;
pub const MAX_BYTE_LIMIT: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Engine,
    Gateway,
    Client,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceStatus {
    Ok,
    Unsupported,
    NotPresent,
    Unreadable,
    GatewayUnreachable,
    TeamGateway,
    GatewayTooOld,
    Busy,
}

#[derive(Clone, Debug)]
pub struct Query {
    source: Option<Source>,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    contains: Vec<String>,
    regex: Option<regex::Regex>,
    label: Option<String>,
    pid: Option<u32>,
    limit: usize,
    byte_limit: usize,
    retained_from: DateTime<Utc>,
}

impl Query {
    pub fn includes(&self, source: Source) -> bool {
        self.source.is_none_or(|selected| selected == source)
    }

    pub fn machine_sources(&self) -> impl Iterator<Item = Source> + '_ {
        [Source::Gateway, Source::Client]
            .into_iter()
            .filter(|source| self.includes(*source))
    }

    pub fn engine_only(&self) -> bool {
        self.source == Some(Source::Engine)
    }

    pub fn forward_params(&self) -> Vec<(&'static str, String)> {
        let mut params = vec![
            ("since", self.since.to_rfc3339()),
            ("until", self.until.to_rfc3339()),
            ("limit", self.limit.to_string()),
            ("byte_limit", self.byte_limit.to_string()),
            ("source", self.source.map_or("all", source_name).into()),
        ];
        params.extend(
            self.contains
                .iter()
                .cloned()
                .map(|value| ("contains", value)),
        );
        params.extend(self.label.iter().cloned().map(|value| ("label", value)));
        params.extend(
            self.regex
                .iter()
                .map(|regex| ("regex", regex.as_str().into())),
        );
        params.extend(self.pid.map(|pid| ("pid", pid.to_string())));
        params
    }

    pub fn summary(&self) -> String {
        format!(
            "since {} until {}, {} contains, regex {}, label {:?}, pid {:?}",
            self.since.to_rfc3339(),
            self.until.to_rfc3339(),
            self.contains.len(),
            self.regex.is_some(),
            self.label,
            self.pid
        )
    }
}

pub fn parse(raw: Option<&str>, now: DateTime<Utc>) -> Result<Query, String> {
    parse_query(raw, now, true)
}

pub fn parse_inbox(raw: Option<&str>, now: DateTime<Utc>) -> Result<Query, String> {
    parse_query(raw, now, false)
}

fn parse_query(raw: Option<&str>, now: DateTime<Utc>, live: bool) -> Result<Query, String> {
    let mut source = None;
    let mut since = None;
    let mut until = None;
    let mut contains = Vec::new();
    let mut regex = None;
    let mut label = None;
    let mut pid = None;
    let mut limit = None;
    let mut byte_limit = None;
    for pair in raw.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode(key)?;
        let value = decode(value)?;
        match key.as_str() {
            "source" if live => {
                let selected = match value.as_str() {
                    "engine" => Some(Source::Engine),
                    "gateway" => Some(Source::Gateway),
                    "client" => Some(Source::Client),
                    "all" => None,
                    _ => return Err("`source` must be engine, gateway, client or all".into()),
                };
                set_once(&mut source, "source", selected)?;
            }
            "since" => set_once(&mut since, "since", parse_time(&value, now)?)?,
            "until" => set_once(&mut until, "until", parse_time(&value, now)?)?,
            "contains" => {
                if contains.len() == MAX_CONTAINS {
                    return Err(format!("at most {MAX_CONTAINS} `contains` filters"));
                }
                contains.push(bounded_text("contains", value, MAX_FILTER_BYTES)?);
            }
            "regex" => {
                let pattern = bounded_text("regex", value, MAX_FILTER_BYTES)?;
                let compiled = regex::RegexBuilder::new(&pattern)
                    .size_limit(REGEX_SIZE_LIMIT)
                    .build()
                    .map_err(|e| format!("`regex` does not compile: {e}"))?;
                set_once(&mut regex, "regex", compiled)?;
            }
            "label" => {
                let text = bounded_text("label", value, MAX_LABEL_BYTES)?;
                set_once(&mut label, "label", text)?;
            }
            "pid" => {
                let parsed = value
                    .parse::<u32>()
                    .map_err(|_| format!("`pid` must be a process id, got {value:?}"))?;
                set_once(&mut pid, "pid", parsed)?;
            }
            "limit" => set_once(&mut limit, "limit", count("limit", &value, MAX_LIMIT)?)?,
            "byte_limit" => set_once(
                &mut byte_limit,
                "byte_limit",
                count("byte_limit", &value, MAX_BYTE_LIMIT)?,
            )?,
            other => return Err(format!("unknown parameter `{other}`")),
        }
    }
    let until = until.unwrap_or(now);
    let since = since.unwrap_or(until - DEFAULT_SINCE);
    if since > until {
        return Err("`since` is after `until`".into());
    }
    if until - since > MAX_WINDOW {
        return Err(format!(
            "the window is longer than {} days",
            MAX_WINDOW.num_days()
        ));
    }
    Ok(Query {
        source: source.flatten(),
        since,
        until,
        contains,
        regex,
        label,
        pid,
        limit: limit.unwrap_or(DEFAULT_LIMIT),
        byte_limit: byte_limit.unwrap_or(DEFAULT_BYTE_LIMIT),
        retained_from: now - writer::RETENTION,
    })
}

fn decode(text: &str) -> Result<String, String> {
    urlencoding::decode(&text.replace('+', " "))
        .map(|decoded| decoded.into_owned())
        .map_err(|_| format!("{text:?} is not valid UTF-8 once decoded"))
}

fn set_once<T>(slot: &mut Option<T>, key: &str, value: T) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err(format!("`{key}` given twice"));
    }
    Ok(())
}

fn bounded_text(key: &str, value: String, max: usize) -> Result<String, String> {
    if value.is_empty() {
        return Err(format!("`{key}` is empty"));
    }
    if value.len() > max {
        return Err(format!("`{key}` is longer than {max} bytes"));
    }
    Ok(value)
}

fn count(key: &str, value: &str, max: usize) -> Result<usize, String> {
    match value.parse::<usize>() {
        Ok(0) | Err(_) => Err(format!("`{key}` must be a positive number, got {value:?}")),
        Ok(n) => Ok(n.min(max)),
    }
}

fn parse_time(value: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    if let Ok(time) = DateTime::parse_from_rfc3339(value) {
        return Ok(time.with_timezone(&Utc));
    }
    let refuse = || format!("{value:?} is neither RFC 3339 nor an age like 90m, 2h or 3d");
    let (unit_at, _) = value.char_indices().next_back().ok_or_else(refuse)?;
    let (amount, unit) = value.split_at(unit_at);
    let amount: i64 = amount.parse().map_err(|_| refuse())?;
    let age = match unit {
        "s" => Duration::try_seconds(amount),
        "m" => Duration::try_minutes(amount),
        "h" => Duration::try_hours(amount),
        "d" => Duration::try_days(amount),
        _ => None,
    }
    .filter(|age| *age >= Duration::zero())
    .ok_or_else(refuse)?;
    now.checked_sub_signed(age).ok_or_else(refuse)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct QueryLine {
    pub ts: String,
    pub pid: u32,
    pub label: String,
    pub msg: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
}

type TimelineKey = (DateTime<Utc>, Option<Source>);

impl QueryLine {
    fn key(&self) -> TimelineKey {
        (
            self.ts.parse().expect("checked record timestamp"),
            self.source,
        )
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct QueryResult {
    pub lines: Vec<QueryLine>,
    pub returned: usize,
    pub earlier_matches: usize,
    pub truncated: bool,
    pub byte_size: usize,
    pub coverage_starts_at: Option<String>,
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<Source, SourceStatus>,
    /// Each source the scan budget stopped early, with the time it covers
    /// from. It drops no line.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub partial_sources: BTreeMap<Source, DateTime<Utc>>,
    /// The newest line a byte limit cut. Lines before it drop in a merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    real_byte_cut: Option<TimelineKey>,
    /// Wire only, for an engine that predates `real_byte_cut`: the later of
    /// the real cut and the newest budget cut, so it still reads truncated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    byte_cut: Option<TimelineKey>,
}

impl QueryResult {
    pub fn into_public(mut self) -> Self {
        self.real_byte_cut = None;
        self.byte_cut = None;
        self
    }

    pub fn unavailable(source: Source, status: SourceStatus) -> Self {
        Self {
            lines: Vec::new(),
            returned: 0,
            earlier_matches: 0,
            truncated: false,
            byte_size: 0,
            coverage_starts_at: None,
            hint: None,
            sources: BTreeMap::from([(source, status)]),
            partial_sources: BTreeMap::new(),
            real_byte_cut: None,
            byte_cut: None,
        }
    }

    /// A reply that names neither new field came from a writer that knew
    /// only `byte_cut`, and there it was always a real byte cut.
    fn real_cut(&self) -> Option<TimelineKey> {
        if self.real_byte_cut.is_some() || !self.partial_sources.is_empty() {
            self.real_byte_cut
        } else {
            self.byte_cut
        }
    }
}

pub fn machine_unavailable(query: &Query, status: SourceStatus) -> QueryResult {
    merge(
        query,
        query
            .machine_sources()
            .map(|source| QueryResult::unavailable(source, status)),
    )
}

pub fn run_source(dir: &Path, query: &Query, source: Source) -> QueryResult {
    match run(dir, query, source) {
        Ok(answer) => answer,
        Err(error) => QueryResult::unavailable(
            source,
            match error.kind() {
                std::io::ErrorKind::NotFound => SourceStatus::NotPresent,
                _ => SourceStatus::Unreadable,
            },
        ),
    }
}

pub fn run(dir: &Path, query: &Query, source: Source) -> std::io::Result<QueryResult> {
    run_with_budget(dir, query, source, SCAN_BUDGET_BYTES)
}

fn run_with_budget(
    dir: &Path,
    query: &Query,
    source: Source,
    budget: u64,
) -> std::io::Result<QueryResult> {
    let window = Window {
        since: query.since,
        until: query.until,
        retained_from: query.retained_from,
    };
    let mut scan = Scan::default();
    let mut outcome = segment_scan::scan(dir, &window, budget, |item| {
        if let Item::Record { key, record } = item {
            scan.add(query, key, record, Some(source));
        }
        ControlFlow::Continue(())
    })?;
    if let Some(error) = std::mem::take(&mut outcome.errors).into_iter().next() {
        return Err(error);
    }
    let coverage = outcome.coverage_start(&window);
    Ok(scan.finish(
        query,
        coverage,
        outcome
            .covered_from
            .map(|ts| (source, ts))
            .into_iter()
            .collect(),
        BTreeMap::from([(source, SourceStatus::Ok)]),
    ))
}

pub fn run_records(
    query: &Query,
    records: impl IntoIterator<Item = Record>,
) -> std::io::Result<QueryResult> {
    let mut scan = Scan::default();
    let mut coverage = None;
    for (index, record) in records.into_iter().enumerate() {
        let Ok(ts) = record.ts.parse::<DateTime<Utc>>() else {
            continue;
        };
        coverage = Some(coverage.map_or(ts, |oldest: DateTime<Utc>| oldest.min(ts)));
        scan.add(query, (ts, 0, index as u64), record, None);
    }
    Ok(scan
        .finish(query, coverage, BTreeMap::new(), BTreeMap::new())
        .into_public())
}

/// Keeps the newest `limit` matches in key order and counts the rest, so
/// memory holds only what the output cap allows.
#[derive(Default)]
struct Scan {
    kept: BTreeMap<RecordKey, QueryLine>,
    matches: usize,
}

impl Scan {
    fn add(&mut self, query: &Query, key: RecordKey, record: Record, source: Option<Source>) {
        if let Some(line) = matching(query, key.0, record, source) {
            self.kept.insert(key, line);
            self.matches += 1;
            if self.kept.len() > query.limit {
                self.kept.pop_first();
            }
        }
    }

    fn finish(
        self,
        query: &Query,
        coverage: Option<DateTime<Utc>>,
        partial_sources: BTreeMap<Source, DateTime<Utc>>,
        sources: BTreeMap<Source, SourceStatus>,
    ) -> QueryResult {
        let earlier_matches = self.matches - self.kept.len();
        finish(
            query,
            self.kept.into_values().collect(),
            Coverage {
                earlier_matches,
                starts_at: coverage,
                real_byte_cut: None,
                partial_sources,
            },
            sources,
        )
    }
}

/// Merges per-source results. Coverage starts at the newest per-source
/// start, the earliest time every source covered, so one complete source
/// never hides a partial one.
pub fn merge(query: &Query, results: impl IntoIterator<Item = QueryResult>) -> QueryResult {
    let mut lines = Vec::new();
    let mut coverage = Coverage::default();
    let mut sources = BTreeMap::new();
    for result in results {
        coverage.real_byte_cut = coverage.real_byte_cut.max(result.real_cut());
        coverage.earlier_matches += result.earlier_matches;
        coverage.starts_at = coverage.starts_at.max(
            result
                .coverage_starts_at
                .as_deref()
                .and_then(|ts| ts.parse().ok()),
        );
        for (source, from) in result.partial_sources {
            let newest = coverage.partial_sources.entry(source).or_insert(from);
            *newest = (*newest).max(from);
        }
        lines.extend(result.lines);
        sources.extend(result.sources);
    }
    lines.sort_by_cached_key(QueryLine::key);
    finish(query, lines, coverage, sources)
}

#[derive(Default)]
struct Coverage {
    earlier_matches: usize,
    starts_at: Option<DateTime<Utc>>,
    real_byte_cut: Option<TimelineKey>,
    partial_sources: BTreeMap<Source, DateTime<Utc>>,
}

fn finish(
    query: &Query,
    mut candidates: Vec<QueryLine>,
    coverage: Coverage,
    sources: BTreeMap<Source, SourceStatus>,
) -> QueryResult {
    let Coverage {
        mut earlier_matches,
        starts_at,
        mut real_byte_cut,
        partial_sources,
    } = coverage;
    let mut lines = Vec::new();
    let mut byte_size = 0;
    while let Some(line) = candidates.pop() {
        if lines.len() == query.limit {
            earlier_matches += candidates.len() + 1;
            break;
        }
        let key = line.key();
        let size = serde_json::to_vec(&line)
            .expect("query line serializes")
            .len()
            + 1;
        if real_byte_cut.is_some_and(|cut| key < cut) || byte_size + size > query.byte_limit {
            real_byte_cut = real_byte_cut.max(Some(key));
            earlier_matches += candidates.len() + 1;
            break;
        }
        byte_size += size;
        lines.push(line);
    }
    lines.reverse();
    let truncated = real_byte_cut.is_some() || !partial_sources.is_empty();
    let byte_cut = real_byte_cut.max(partial_sources.values().max().map(|ts| (*ts, None)));
    let coverage_starts_at = starts_at.map(|ts| ts.to_rfc3339());
    let mut warnings = hint(
        query,
        &lines,
        earlier_matches,
        real_byte_cut.is_some(),
        &partial_sources,
        starts_at,
    );
    if sources
        .values()
        .any(|status| *status == SourceStatus::TeamGateway)
    {
        warnings.push("Client logs on a team or paired gateway require Send diagnostics".into());
    }
    QueryResult {
        returned: lines.len(),
        lines,
        earlier_matches,
        truncated,
        byte_size,
        coverage_starts_at,
        hint: (!warnings.is_empty()).then(|| warnings.join("; ")),
        sources,
        partial_sources,
        real_byte_cut,
        byte_cut,
    }
}

fn matching(
    query: &Query,
    ts: DateTime<Utc>,
    record: Record,
    source: Option<Source>,
) -> Option<QueryLine> {
    if ts < query.since || ts > query.until {
        return None;
    }
    if query.pid.is_some_and(|pid| pid != record.pid) {
        return None;
    }
    let label = sanitize::for_read(&record.label);
    let msg = record.render(Destination::Owner);
    if let Some(wanted) = &query.label {
        let tagged = msg
            .strip_prefix('[')
            .and_then(|rest| rest.split_once(']'))
            .is_some_and(|(tag, _)| tag.eq_ignore_ascii_case(wanted));
        if !tagged && !label.eq_ignore_ascii_case(wanted) {
            return None;
        }
    }
    if !query
        .contains
        .iter()
        .all(|text| msg.contains(text.as_str()))
    {
        return None;
    }
    if query.regex.as_ref().is_some_and(|re| !re.is_match(&msg)) {
        return None;
    }
    Some(QueryLine {
        ts: record.ts,
        pid: record.pid,
        label,
        msg,
        source,
    })
}

fn hint(
    query: &Query,
    lines: &[QueryLine],
    earlier_matches: usize,
    byte_cut: bool,
    partial_sources: &BTreeMap<Source, DateTime<Utc>>,
    coverage_starts_at: Option<DateTime<Utc>>,
) -> Vec<String> {
    let predates = coverage_starts_at.is_some_and(|oldest| query.since < oldest);
    let mut warnings = Vec::new();
    if predates {
        warnings.push(
            if lines.is_empty() && earlier_matches == 0 && partial_sources.is_empty() {
                "no match; the window starts before the oldest retained line".to_string()
            } else {
                "partial history; the window starts before the oldest retained line".to_string()
            },
        );
    }
    for (source, from) in partial_sources {
        warnings.push(format!(
            "the scan budget stopped the {} log early; it covers from {}",
            source_name(*source),
            from.to_rfc3339()
        ));
    }
    if earlier_matches > 0 {
        let cause = if byte_cut { "byte_limit" } else { "limit" };
        warnings.push(format!(
            "{earlier_matches} earlier matches left out by {cause}; narrow the filters or move `until` back"
        ));
    }
    warnings
}

fn source_name(source: Source) -> &'static str {
    match source {
        Source::Engine => "engine",
        Source::Gateway => "gateway",
        Source::Client => "client",
    }
}

#[cfg(test)]
#[path = "query_tests.rs"]
mod tests;
