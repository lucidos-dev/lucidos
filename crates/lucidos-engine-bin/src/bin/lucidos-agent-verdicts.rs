//! Producer CLI for coding-agent drift verification, contract checks and verdict feed updates.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant, SystemTime};

use chrono::Utc;
use lucidos_agent_claude_code::ClaudeCodeDriver;
use lucidos_agent_codex::CodexDriver;
use lucidos_agent_copilot::CopilotDriver;
use lucidos_agent_pi::PiDriver;
use lucidos_engine::engine::coding_agent_updates::verdicts::{
    fetch_published, parse_unverified, ArtifactDigest, Feed, Verdict, VerifiedFeed, Withdrawal,
};
use lucidos_engine::engine::managed_binary::{ResolvedRelease, UpstreamSpec, DARWIN_ARM64};
use lucidos_engine::runtime::agent_driver::CodingAgentDriver;
use semver::Version;
use serde::{Deserialize, Serialize};

type Error = Box<dyn std::error::Error + Send + Sync>;

const DEFAULT_GH_REPO: &str = "lucidos-dev/lucidos";
const SMOKE_WORKFLOW: &str = "agent-release-smoke.yml";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DriftOutcome {
    InStep,
    Drift,
    Unknown,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum CheckStatus {
    Verified,
    AlreadyVerified,
    Withdrawn,
    Drift,
    Unknown,
    MacosSmokeFailed,
}

impl CheckStatus {
    fn exit_code(&self) -> ExitCode {
        match self {
            CheckStatus::Verified | CheckStatus::AlreadyVerified | CheckStatus::Withdrawn => {
                ExitCode::SUCCESS
            }
            CheckStatus::Drift => ExitCode::from(1),
            CheckStatus::Unknown => ExitCode::from(2),
            CheckStatus::MacosSmokeFailed => ExitCode::from(3),
        }
    }
}

#[derive(Debug, Serialize)]
struct CheckReport {
    status: CheckStatus,
    agent: String,
    version: String,
    protocol_revision: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    serial: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

struct AgentTarget {
    id: String,
    spec: &'static UpstreamSpec,
    protocol_revision: u32,
    macos_arm64_target: &'static str,
    verification_script: &'static str,
    binary_flag: &'static str,
}

fn agent_target(agent: &str) -> Result<AgentTarget, Error> {
    let claude = ClaudeCodeDriver::new();
    let codex = CodexDriver::new();
    let pi = PiDriver::new();
    let copilot = CopilotDriver::new();
    let (driver, macos_arm64_target, verification_script, binary_flag): (
        &dyn CodingAgentDriver,
        _,
        _,
        _,
    ) = match agent {
        "claude-code" => (
            &claude,
            DARWIN_ARM64,
            "crates/lucidos-app/e2e/fake-claude-code/drift-check.mjs",
            "--real",
        ),
        "codex" => (
            &codex,
            "aarch64-apple-darwin",
            "crates/lucidos-app/e2e/fake-codex/drift-check.mjs",
            "--real",
        ),
        "pi" => (&pi, DARWIN_ARM64, "scripts/pi-contract/run.sh", "--pi"),
        "copilot" => (
            &copilot,
            DARWIN_ARM64,
            "scripts/copilot-contract/run.sh",
            "--copilot",
        ),
        other => return Err(format!("unsupported agent for verdict feed: {other}").into()),
    };
    let spec = driver
        .upstream_install_spec()
        .ok_or_else(|| format!("{agent} has no upstream install spec"))?;
    let protocol_revision = driver
        .protocol_revision()
        .ok_or_else(|| format!("{agent} has no protocol revision"))?;
    Ok(AgentTarget {
        id: driver.id().as_str().to_owned(),
        spec,
        protocol_revision,
        macos_arm64_target,
        verification_script,
        binary_flag,
    })
}

fn verify_clean_origin_main(repo: &Path) -> Result<(), Error> {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["status", "--porcelain"])
        .output()?;
    if !status.status.success() {
        return Err(format!(
            "git status failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&status.stderr).trim()
        )
        .into());
    }
    if !String::from_utf8_lossy(&status.stdout).trim().is_empty() {
        return Err("refusing to produce a verdict from a dirty checkout".into());
    }
    let head = git_rev_parse(repo, "HEAD")?;
    let origin_main = git_rev_parse(repo, "origin/main")?;
    if head != origin_main {
        return Err(format!(
            "refusing to produce a verdict: HEAD ({head}) differs from origin/main ({origin_main})"
        )
        .into());
    }
    Ok(())
}

fn git_rev_parse(repo: &Path, rev: &str) -> Result<String, Error> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", rev])
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "git rev-parse {rev} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn run_verification(
    target: &AgentTarget,
    repo: &Path,
    real_binary: &Path,
) -> Result<(DriftOutcome, String), Error> {
    let script = repo.join(target.verification_script);
    let mut command = if script.extension().is_some_and(|ext| ext == "mjs") {
        let mut node = Command::new("node");
        node.arg(script);
        node
    } else {
        Command::new(script)
    };
    let output = command.arg(target.binary_flag).arg(real_binary).output()?;
    let combined = combine_output(&output.stdout, &output.stderr);
    match output.status.code() {
        Some(0) => Ok((DriftOutcome::InStep, combined)),
        Some(1) => Ok((DriftOutcome::Drift, combined)),
        Some(2) => Ok((DriftOutcome::Unknown, combined)),
        other => {
            Err(format!("verification exited with unexpected status {other:?}: {combined}").into())
        }
    }
}

fn combine_output(stdout: &[u8], stderr: &[u8]) -> String {
    let out = String::from_utf8_lossy(stdout).trim().to_owned();
    let err = String::from_utf8_lossy(stderr).trim().to_owned();
    match (out.is_empty(), err.is_empty()) {
        (true, true) => String::new(),
        (false, true) => out,
        (true, false) => err,
        (false, false) => format!("{out}\n{err}"),
    }
}

fn resolve_github_token(smoke: &Smoke<'_>) -> Result<String, Error> {
    if let Ok(token) = std::env::var("GH_TOKEN") {
        if !token.trim().is_empty() {
            return Ok(token);
        }
    }
    let account = std::env::var("GH_ACCOUNT_GITHUB_COM").map_err(|_| {
        "GitHub dispatch requires GH_TOKEN or GH_ACCOUNT_GITHUB_COM; refusing active gh account fallback"
    })?;
    if account.trim().is_empty() {
        return Err("GH_ACCOUNT_GITHUB_COM is empty".into());
    }
    let mut cmd = Command::new("gh");
    cmd.args(["auth", "token", "-h", "github.com", "-u", account.trim()]);
    let bytes = smoke.call(cmd, "auth token")?;
    let token = String::from_utf8_lossy(&bytes).trim().to_owned();
    if token.is_empty() {
        return Err("gh auth token returned an empty token".into());
    }
    Ok(token)
}

#[derive(Clone, Deserialize)]
struct GhRun {
    #[serde(rename = "databaseId")]
    database_id: u64,
    #[serde(default, rename = "displayTitle")]
    display_title: String,
    #[serde(rename = "createdAt")]
    created_at: chrono::DateTime<Utc>,
    status: String,
    conclusion: Option<String>,
}

fn expected_smoke_run_title(agent: &str, version: &Version, correlation_id: &str) -> String {
    format!("macOS launch check ({agent} {version}) [{correlation_id}]")
}

fn find_dispatched_run(
    runs: &[GhRun],
    expected_title: &str,
    started_at: chrono::DateTime<Utc>,
) -> Option<u64> {
    let matching: Vec<&GhRun> = runs
        .iter()
        .filter(|run| run.created_at >= started_at && run.display_title == expected_title)
        .collect();
    if let Some(passed) = matching
        .iter()
        .filter(|run| run.status == "completed" && run.conclusion.as_deref() == Some("success"))
        .min_by_key(|run| (run.created_at, run.database_id))
    {
        return Some(passed.database_id);
    }
    if let Some(active) = matching
        .iter()
        .filter(|run| run.status != "completed")
        .min_by_key(|run| (run.created_at, run.database_id))
    {
        return Some(active.database_id);
    }
    matching
        .into_iter()
        .min_by_key(|run| (run.created_at, run.database_id))
        .map(|run| run.database_id)
}

enum LookupError {
    Transient(Error),
    Fatal(Error),
}

const MIN_DISPATCH_TIME: Duration = Duration::from_secs(60);
const SMOKE_LIMIT: Duration = Duration::from_secs(25 * 60);
const NO_RUNNER: &str =
    "The job was not acquired by Runner of type hosted even after multiple attempts";

struct SmokeRequest<'a> {
    repo: &'a str,
    agent: &'a str,
    version: &'a Version,
    url: &'a str,
    digest: &'a str,
}

type Execute<'a> = dyn Fn(Command, Duration) -> Result<Vec<u8>, Error> + 'a;

struct Smoke<'a> {
    deadline: Instant,
    now: &'a dyn Fn() -> Instant,
    sleep: &'a dyn Fn(Duration),
    execute: &'a Execute<'a>,
}

fn batch_deadline(raw: &str, now: Instant, wall: SystemTime) -> Result<Instant, Error> {
    let end = SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(raw.parse()?))
        .ok_or("invalid smoke deadline")?;
    now.checked_add(end.duration_since(wall).unwrap_or_default())
        .ok_or_else(|| "invalid smoke deadline".into())
}

fn bounded_output(command: Command, limit: Duration) -> Result<Vec<u8>, Error> {
    let output = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            let mut child = tokio::process::Command::from(command);
            child.kill_on_drop(true);
            tokio::time::timeout(limit, child.output()).await
        })
    })
    .map_err(|_| "GitHub command timed out")??;
    if !output.status.success() {
        return Err(combine_output(&output.stdout, &output.stderr).into());
    }
    Ok(output.stdout)
}

impl Smoke<'_> {
    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since((self.now)())
    }

    fn pause(&self, delay: Duration) {
        (self.sleep)(delay.min(self.remaining()));
    }

    fn call(&self, cmd: Command, label: &str) -> Result<Vec<u8>, Error> {
        let limit = self.remaining().min(Duration::from_secs(30));
        if limit.is_zero() {
            return Err(format!("GitHub API deadline expired before {label}").into());
        }
        let result = (self.execute)(cmd, limit);
        if self.remaining().is_zero() {
            return Err(format!("GitHub API deadline expired during {label}").into());
        }
        result.map_err(|error| format!("GitHub API {label} failed: {error}").into())
    }

    fn run(&self, request: &SmokeRequest<'_>, token: &str) -> Result<(), Error> {
        for recovery in [false, true] {
            if self.remaining() < MIN_DISPATCH_TIME {
                return Err(if recovery {
                    "capacity loss: insufficient time for recovery"
                } else {
                    "queue budget insufficient for dispatch"
                }
                .into());
            }
            let correlation = uuid::Uuid::new_v4().to_string();
            let title = expected_smoke_run_title(request.agent, request.version, &correlation);
            let started = Utc::now() - chrono::Duration::seconds(5);
            let gh = |args: &[&str], label: &str| {
                let mut cmd = Command::new("gh");
                cmd.env("GH_TOKEN", token).args(args);
                self.call(cmd, label)
            };
            let fields = "databaseId,displayTitle,createdAt,status,conclusion";
            let mut lookup = || {
                let bytes = gh(
                    &[
                        "run",
                        "list",
                        "--repo",
                        request.repo,
                        "--workflow",
                        SMOKE_WORKFLOW,
                        "--event",
                        "workflow_dispatch",
                        "--limit",
                        "20",
                        "--json",
                        fields,
                    ],
                    "run list",
                )
                .map_err(LookupError::Transient)?;
                let runs: Vec<GhRun> =
                    serde_json::from_slice(&bytes).map_err(|e| LookupError::Fatal(e.into()))?;
                Ok(find_dispatched_run(&runs, &title, started))
            };
            let dispatch = || {
                if self.remaining() < MIN_DISPATCH_TIME {
                    return Err("queue budget insufficient for dispatch".into());
                }
                gh(
                    &[
                        "workflow",
                        "run",
                        SMOKE_WORKFLOW,
                        "--repo",
                        request.repo,
                        "--ref",
                        "main",
                        "-f",
                        &format!("agent={}", request.agent),
                        "-f",
                        &format!("version={}", request.version),
                        "-f",
                        &format!("artifact_url={}", request.url),
                        "-f",
                        &format!("sha256={}", request.digest),
                        "-f",
                        &format!("correlation_id={correlation}"),
                    ],
                    "workflow run",
                )
                .map(|_| ())
            };
            let pause = |delay| self.pause(delay);
            let id = match dispatch_smoke(dispatch, &mut lookup, pause)? {
                Some(id) => id,
                None => poll_for_dispatched_run(lookup, pause)?,
            };
            let view = || {
                gh(
                    &[
                        "run",
                        "view",
                        &id.to_string(),
                        "--repo",
                        request.repo,
                        "--json",
                        &format!("{fields},attempt"),
                    ],
                    "run view",
                )
            };
            let conclusion = self.wait(id, &title, started, view)?;
            if conclusion == "success" {
                return Ok(());
            }
            if conclusion != "failure"
                || !Self::capacity_loss(request, id, |path| {
                    gh(&["api", path], "capacity evidence")
                })?
            {
                return Err(format!(
                    "macOS launch check run {id} finished with conclusion {conclusion}"
                )
                .into());
            }
            if recovery {
                return Err(
                    format!("macOS runner capacity exhausted on run {id} after recovery").into(),
                );
            }
            eprintln!("macOS runner capacity unavailable for run {id}");
        }
        unreachable!()
    }

    fn capacity_loss(
        request: &SmokeRequest<'_>,
        id: u64,
        api: impl Fn(&str) -> Result<Vec<u8>, Error>,
    ) -> Result<bool, Error> {
        let base = format!("repos/{}", request.repo);
        let bytes = api(&format!("{base}/actions/runs/{id}/attempts/1/jobs"))?;
        let response: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| format!("GitHub API invalid jobs for run {id}: {e}"))?;
        let Some([job]) = response["jobs"].as_array().map(Vec::as_slice) else {
            return Ok(false);
        };
        let Some(job_id) = job["id"].as_u64().filter(|v| *v > 0) else {
            return Ok(false);
        };
        if response["total_count"] != 1
            || job["run_id"] != id
            || job["run_attempt"] != 1
            || job["name"]
                != format!(
                    "macOS arm64 launch check ({} {})",
                    request.agent, request.version
                )
            || job["status"] != "completed"
            || job["conclusion"] != "cancelled"
            || job["runner_id"] != 0
            || job["runner_name"] != ""
            || !job["steps"].as_array().is_some_and(Vec::is_empty)
        {
            return Ok(false);
        }
        let bytes = api(&format!("{base}/check-runs/{job_id}/annotations"))?;
        let annotations: Vec<serde_json::Value> = serde_json::from_slice(&bytes)
            .map_err(|e| format!("GitHub API invalid annotations for job {job_id}: {e}"))?;
        Ok(annotations.iter().any(|a| a["message"] == NO_RUNNER))
    }

    fn wait(
        &self,
        id: u64,
        title: &str,
        started: chrono::DateTime<Utc>,
        mut view: impl FnMut() -> Result<Vec<u8>, Error>,
    ) -> Result<String, Error> {
        #[derive(Deserialize)]
        struct Viewed {
            #[serde(flatten)]
            run: GhRun,
            attempt: u32,
        }
        let mut failures = 0;
        let mut phase = "queue";
        while !self.remaining().is_zero() {
            match view() {
                Err(error) => {
                    failures += 1;
                    if failures > 5 || self.remaining() <= Duration::from_secs(10) {
                        return Err(error);
                    }
                }
                Ok(bytes) => {
                    failures = 0;
                    let Viewed { run, attempt } = serde_json::from_slice(&bytes)
                        .map_err(|e| format!("GitHub API invalid run {id}: {e}"))?;
                    if run.database_id != id
                        || run.display_title != title
                        || run.created_at < started
                        || attempt != 1
                    {
                        return Err(format!(
                            "GitHub API returned unexpected identity for run {id}"
                        )
                        .into());
                    }
                    if self.remaining().is_zero() {
                        break;
                    }
                    if run.status == "completed" {
                        return run
                            .conclusion
                            .ok_or_else(|| "GitHub API omitted completed run conclusion".into());
                    }
                    if run.status == "in_progress" {
                        phase = "execution";
                    }
                }
            }
            self.pause(Duration::from_secs(10));
        }
        Err(format!("macOS launch check {phase} deadline expired for run {id}").into())
    }
}

fn dispatch_smoke(
    mut dispatch: impl FnMut() -> Result<(), Error>,
    mut find_existing: impl FnMut() -> Result<Option<u64>, LookupError>,
    mut sleep: impl FnMut(Duration),
) -> Result<Option<u64>, Error> {
    let mut last_dispatch_error = match dispatch() {
        Ok(()) => return Ok(None),
        Err(error) => error,
    };
    for delay in [5, 15] {
        sleep(Duration::from_secs(delay));
        match find_existing() {
            Ok(Some(run_id)) => return Ok(Some(run_id)),
            Ok(None) => match dispatch() {
                Ok(()) => return Ok(None),
                Err(error) => last_dispatch_error = error,
            },
            Err(LookupError::Fatal(error)) => return Err(error),
            Err(LookupError::Transient(_)) => {}
        }
    }
    sleep(Duration::from_secs(5));
    match find_existing() {
        Ok(Some(run_id)) => Ok(Some(run_id)),
        Ok(None) => Err(last_dispatch_error),
        Err(LookupError::Fatal(error)) => Err(error),
        Err(LookupError::Transient(lookup_error)) => Err(format!(
            "{last_dispatch_error}; could not verify whether a run was created: {lookup_error}"
        )
        .into()),
    }
}

fn poll_for_dispatched_run(
    mut find_existing: impl FnMut() -> Result<Option<u64>, LookupError>,
    mut sleep: impl FnMut(Duration),
) -> Result<u64, Error> {
    let mut last_error = None;
    for _ in 0..24 {
        sleep(Duration::from_secs(5));
        match find_existing() {
            Ok(Some(found)) => return Ok(found),
            Ok(None) => last_error = None,
            Err(LookupError::Fatal(error)) => return Err(error),
            Err(LookupError::Transient(error)) => last_error = Some(error),
        }
    }
    Err(last_error
        .unwrap_or_else(|| "dispatched macOS launch check run did not appear on GitHub".into()))
}

#[derive(Clone, Debug)]
struct VerifiedPublishedFeed {
    feed: Feed,
    raw_bytes: Vec<u8>,
}

type PublishedFeed = Result<VerifiedPublishedFeed, Error>;

async fn fetch_published_feed() -> PublishedFeed {
    let mut backoff = [1, 2].into_iter();
    loop {
        match fetch_published().await {
            Ok((document, signature)) => return verify_published_feed(&document, &signature),
            Err(error) => match backoff.next() {
                Some(seconds) => tokio::time::sleep(Duration::from_secs(seconds)).await,
                None => return Err(error.into()),
            },
        }
    }
}

fn verify_published_feed(document: &[u8], signature: &[u8]) -> PublishedFeed {
    let signature = std::str::from_utf8(signature)?;
    let verified = VerifiedFeed::verify(document, signature)?;
    Ok(VerifiedPublishedFeed {
        feed: verified.feed().clone(),
        raw_bytes: document.to_vec(),
    })
}

#[derive(Clone, Debug)]
struct LocalFeed {
    feed: Feed,
    raw_bytes: Vec<u8>,
}

fn read_local_feed(path: &Path) -> Result<Option<LocalFeed>, Error> {
    let raw_bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let feed = parse_unverified(&raw_bytes)
        .map_err(|error| format!("invalid local verdict feed {}: {error}", path.display()))?;
    Ok(Some(LocalFeed { feed, raw_bytes }))
}

#[derive(Debug)]
struct StartingFeed {
    feed: Feed,
    published_bytes: Option<Vec<u8>>,
    notice: Option<String>,
}

fn select_starting_feed(
    local: Option<LocalFeed>,
    published: &PublishedFeed,
    offline: bool,
) -> Result<StartingFeed, Error> {
    match (local, published) {
        (None, Ok(published)) => Ok(StartingFeed {
            feed: published.feed.clone(),
            published_bytes: Some(published.raw_bytes.clone()),
            notice: Some(format!(
                "Starting from published verdict feed at serial {}",
                published.feed.serial
            )),
        }),
        (None, Err(error)) => Err(format!(
            "local verdict feed is missing and published feed could not be used: {error}"
        )
        .into()),
        (Some(local), Ok(published)) if published.feed.serial > local.feed.serial => {
            Ok(StartingFeed {
                feed: published.feed.clone(),
                published_bytes: Some(published.raw_bytes.clone()),
                notice: Some(format!(
                    "Using published verdict feed at serial {} instead of local serial {}",
                    published.feed.serial, local.feed.serial
                )),
            })
        }
        (Some(local), Ok(published)) if published.feed.serial == local.feed.serial => {
            if published.feed != local.feed {
                return Err(format!(
                    "local and published verdict feeds at the same serial ({}) disagree",
                    local.feed.serial
                )
                .into());
            }
            if published.raw_bytes != local.raw_bytes {
                return Ok(StartingFeed {
                    feed: published.feed.clone(),
                    published_bytes: Some(published.raw_bytes.clone()),
                    notice: Some(format!(
                        "Replacing local verdict feed bytes at serial {} with published bytes",
                        published.feed.serial
                    )),
                });
            }
            Ok(StartingFeed {
                feed: local.feed,
                published_bytes: None,
                notice: None,
            })
        }
        (Some(local), Ok(_)) => Ok(StartingFeed {
            feed: local.feed,
            published_bytes: None,
            notice: None,
        }),
        (Some(local), Err(error)) if offline => {
            let notice = format!(
                "WARNING: published verdict feed could not be used: {error}; using local serial {} (--offline)",
                local.feed.serial
            );
            Ok(StartingFeed {
                feed: local.feed,
                published_bytes: None,
                notice: Some(notice),
            })
        }
        (Some(local), Err(error)) => Err(format!(
            "published verdict feed could not be used ({error}); refusing to fall back to local serial {} without --offline",
            local.feed.serial
        )
        .into()),
    }
}

#[derive(Clone, Copy)]
struct FeedFile<'a> {
    path: &'a Path,
    published: &'a PublishedFeed,
    offline: bool,
}

impl FeedFile<'_> {
    fn read(self) -> Result<Feed, Error> {
        let _lock = lock_feed(self.path)?;
        let starting = self.starting_feed()?;
        if let Some(bytes) = &starting.published_bytes {
            write_bytes_atomic(self.path, bytes)?;
        }
        Ok(starting.feed)
    }

    fn starting_feed(self) -> Result<StartingFeed, Error> {
        let starting =
            select_starting_feed(read_local_feed(self.path)?, self.published, self.offline)?;
        if let Some(notice) = &starting.notice {
            // INVARIANT: CLI diagnostics stay on stderr so stdout remains a JSON report.
            eprintln!("{notice}");
        }
        Ok(starting)
    }
}

struct FeedLock(fs::File);

impl Drop for FeedLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn feed_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn lock_feed(path: &Path) -> Result<FeedLock, Error> {
    let dir = feed_dir(path);
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map(|name| format!(".{}.lock", name.to_string_lossy()))
        .unwrap_or_else(|| ".verdicts.lock".into());
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(name))?;
    file.lock()?;
    Ok(FeedLock(file))
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let dir = feed_dir(path);
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut tmp, bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

fn write_feed_atomic(path: &Path, feed: &Feed) -> Result<(), Error> {
    let mut bytes = serde_json::to_vec_pretty(feed)?;
    bytes.push(b'\n');
    write_bytes_atomic(path, &bytes)
}

fn save_next_feed(path: &Path, mut feed: Feed) -> Result<u64, Error> {
    feed.serial = feed
        .serial
        .checked_add(1)
        .ok_or("verdict feed serial exhausted")?;
    feed.issued_at = Utc::now();
    write_feed_atomic(path, &feed)?;
    Ok(feed.serial)
}

fn mutate_feed<F>(file: FeedFile<'_>, mutate: F) -> Result<Option<u64>, Error>
where
    F: FnOnce(&mut Feed) -> Result<bool, Error>,
{
    let _lock = lock_feed(file.path)?;
    let mut starting = file.starting_feed()?;
    if !mutate(&mut starting.feed)? {
        if let Some(bytes) = &starting.published_bytes {
            write_bytes_atomic(file.path, bytes)?;
        }
        return Ok(None);
    }
    save_next_feed(file.path, starting.feed).map(Some)
}

fn record_latest_upstream(file: FeedFile<'_>, agent: &str, version: &Version) -> Result<(), Error> {
    mutate_feed(file, |feed| {
        let latest = &mut feed
            .agents
            .entry(agent.to_owned())
            .or_default()
            .latest_upstream;
        if latest
            .as_ref()
            .is_none_or(|old| version.cmp_precedence(old).is_gt())
        {
            *latest = Some(version.clone());
            Ok(true)
        } else {
            Ok(false)
        }
    })?;
    Ok(())
}

fn withdrawn_reason<'a>(feed: &'a Feed, agent: &str, version: &Version) -> Option<&'a str> {
    feed.agents
        .get(agent)?
        .withdrawn
        .iter()
        .find(|w| &w.version == version)
        .map(|w| w.reason.as_str())
}

fn already_verified(
    feed: &Feed,
    agent: &str,
    version: &Version,
    protocol_revision: u32,
    artifacts: &BTreeMap<String, ArtifactDigest>,
) -> bool {
    let Some(entry) = feed.agents.get(agent) else {
        return false;
    };
    if entry.withdrawn.iter().any(|w| &w.version == version) {
        return false;
    }
    entry.verified.iter().any(|verdict| {
        &verdict.version == version
            && verdict.protocol_revision <= protocol_revision
            && &verdict.artifacts == artifacts
    })
}

fn record_verdict(
    file: FeedFile<'_>,
    agent: &str,
    version: Version,
    protocol_revision: u32,
    artifacts: BTreeMap<String, ArtifactDigest>,
) -> Result<u64, Error> {
    mutate_feed(file, |feed| {
        let entry = feed.agents.entry(agent.to_owned()).or_default();
        if entry.withdrawn.iter().any(|w| w.version == version) {
            return Err(
                format!("refusing to verify withdrawn version {version} for {agent}").into(),
            );
        }
        entry.verified.retain(|v| v.version != version);
        entry.verified.push(Verdict {
            version,
            protocol_revision,
            artifacts,
        });
        entry.verified.sort_by(|a, b| a.version.cmp(&b.version));
        Ok(true)
    })?
    .ok_or_else(|| "verdict mutation unexpectedly skipped".into())
}

fn record_withdrawal(
    file: FeedFile<'_>,
    agent: &str,
    version: Version,
    reason: String,
) -> Result<u64, Error> {
    if reason.trim().is_empty() {
        return Err("withdrawal reason must not be empty".into());
    }
    mutate_feed(file, |feed| {
        let entry = feed.agents.entry(agent.to_owned()).or_default();
        entry.withdrawn.retain(|w| w.version != version);
        entry.withdrawn.push(Withdrawal { version, reason });
        entry.withdrawn.sort_by(|a, b| a.version.cmp(&b.version));
        Ok(true)
    })?
    .ok_or_else(|| "withdrawal mutation unexpectedly skipped".into())
}

struct VerdictCandidate {
    agent: String,
    version: Version,
    protocol_revision: u32,
    artifacts: BTreeMap<String, ArtifactDigest>,
}

fn evaluate_and_record<D, S>(
    repo: &Path,
    file: FeedFile<'_>,
    candidate: VerdictCandidate,
    force: bool,
    run_drift: D,
    run_macos_smoke: S,
) -> Result<CheckReport, Error>
where
    D: FnOnce() -> Result<(DriftOutcome, String), Error>,
    S: FnOnce() -> Result<(), Error>,
{
    verify_clean_origin_main(repo)?;
    let existing = file.read()?;
    if let Some(reason) = withdrawn_reason(&existing, &candidate.agent, &candidate.version) {
        return Ok(CheckReport {
            status: CheckStatus::Withdrawn,
            agent: candidate.agent,
            version: candidate.version.to_string(),
            protocol_revision: candidate.protocol_revision,
            serial: Some(existing.serial),
            detail: Some(reason.to_owned()),
        });
    }
    if !force
        && already_verified(
            &existing,
            &candidate.agent,
            &candidate.version,
            candidate.protocol_revision,
            &candidate.artifacts,
        )
    {
        return Ok(CheckReport {
            status: CheckStatus::AlreadyVerified,
            agent: candidate.agent,
            version: candidate.version.to_string(),
            protocol_revision: candidate.protocol_revision,
            serial: Some(existing.serial),
            detail: None,
        });
    }

    let (outcome, detail) = run_drift()?;
    match outcome {
        DriftOutcome::Drift => {
            return Ok(CheckReport {
                status: CheckStatus::Drift,
                agent: candidate.agent,
                version: candidate.version.to_string(),
                protocol_revision: candidate.protocol_revision,
                serial: None,
                detail: Some(detail),
            });
        }
        DriftOutcome::Unknown => {
            return Ok(CheckReport {
                status: CheckStatus::Unknown,
                agent: candidate.agent,
                version: candidate.version.to_string(),
                protocol_revision: candidate.protocol_revision,
                serial: None,
                detail: Some(detail),
            });
        }
        DriftOutcome::InStep => {}
    }

    if let Err(error) = run_macos_smoke() {
        return Ok(CheckReport {
            status: CheckStatus::MacosSmokeFailed,
            agent: candidate.agent,
            version: candidate.version.to_string(),
            protocol_revision: candidate.protocol_revision,
            serial: None,
            detail: Some(error.to_string()),
        });
    }

    let serial = record_verdict(
        file,
        &candidate.agent,
        candidate.version.clone(),
        candidate.protocol_revision,
        candidate.artifacts,
    )?;
    Ok(CheckReport {
        status: CheckStatus::Verified,
        agent: candidate.agent,
        version: candidate.version.to_string(),
        protocol_revision: candidate.protocol_revision,
        serial: Some(serial),
        detail: None,
    })
}

async fn run_check_command(
    agent: &str,
    version_arg: Option<Version>,
    feed_path: &Path,
    repo: &Path,
    github: (&str, Option<Instant>),
    force: bool,
    offline: bool,
) -> Result<CheckReport, Error> {
    verify_clean_origin_main(repo)?;
    let target = agent_target(agent)?;
    let host_platform = target
        .spec
        .platform
        .ok_or("current host platform is unsupported for this agent")?;
    let published = fetch_published_feed().await;
    let file = FeedFile {
        path: feed_path,
        published: &published,
        offline,
    };
    let version = match version_arg {
        Some(version) => version,
        None => {
            let version = (target.spec.latest_hint)().await?.version;
            record_latest_upstream(file, &target.id, &version)?;
            version
        }
    };
    let existing = file.read()?;
    if let Some(reason) = withdrawn_reason(&existing, &target.id, &version) {
        return Ok(CheckReport {
            status: CheckStatus::Withdrawn,
            agent: target.id.clone(),
            version: version.to_string(),
            protocol_revision: target.protocol_revision,
            serial: Some(existing.serial),
            detail: Some(reason.to_owned()),
        });
    }
    let resolved_all = (target.spec.release_artifacts)(version.clone()).await?;
    let host_release = resolved_all
        .get(host_platform)
        .ok_or_else(|| format!("upstream release {version} lacks host target {host_platform}"))?
        .clone();
    let macos_release = resolved_all
        .get(target.macos_arm64_target)
        .ok_or_else(|| {
            format!(
                "upstream release {version} lacks macOS arm64 target {}",
                target.macos_arm64_target
            )
        })?
        .clone();
    let artifacts = artifacts_map(&resolved_all);

    if !force
        && already_verified(
            &existing,
            &target.id,
            &version,
            target.protocol_revision,
            &artifacts,
        )
    {
        return Ok(CheckReport {
            status: CheckStatus::AlreadyVerified,
            agent: target.id.clone(),
            version: version.to_string(),
            protocol_revision: target.protocol_revision,
            serial: Some(existing.serial),
            detail: None,
        });
    }

    let scratch = tempfile::tempdir()?;
    let installed = target
        .spec
        .layout
        .install_resolved(scratch.path(), &host_release, |_| {})
        .await?;
    let binary = installed.binary;
    if host_platform != target.macos_arm64_target {
        let macos_scratch = tempfile::tempdir()?;
        target
            .spec
            .layout
            .install_resolved(macos_scratch.path(), &macos_release, |_| {})
            .await?;
    }
    let macos_url = macos_release.url().to_string();
    let macos_sha = macos_release.sha256().to_owned();

    evaluate_and_record(
        repo,
        file,
        VerdictCandidate {
            agent: target.id.clone(),
            version: version.clone(),
            protocol_revision: target.protocol_revision,
            artifacts,
        },
        force,
        || run_verification(&target, repo, &binary),
        || {
            let ceiling = Instant::now() + SMOKE_LIMIT;
            let smoke = Smoke {
                deadline: github.1.unwrap_or(ceiling).min(ceiling),
                now: &Instant::now,
                sleep: &std::thread::sleep,
                execute: &bounded_output,
            };
            let token = resolve_github_token(&smoke)?;
            smoke.run(
                &SmokeRequest {
                    repo: github.0,
                    agent: &target.id,
                    version: &version,
                    url: &macos_url,
                    digest: &macos_sha,
                },
                &token,
            )
        },
    )
}

fn artifacts_map(resolved: &BTreeMap<String, ResolvedRelease>) -> BTreeMap<String, ArtifactDigest> {
    resolved
        .iter()
        .map(|(platform, release)| {
            (
                platform.clone(),
                ArtifactDigest {
                    sha256: release.sha256().to_owned(),
                    size_bytes: release.size_bytes(),
                },
            )
        })
        .collect()
}

fn parse_flag(args: &[String], index: &mut usize, name: &str) -> Result<String, Error> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{name} requires a value").into())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(error) => {
            // INVARIANT: CLI diagnostic output parsed by the cloud trigger.
            eprintln!("ERROR: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<ExitCode, Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(subcommand) = args.first().map(String::as_str) else {
        return Err("usage: lucidos-agent-verdicts <check|withdraw> ...".into());
    };
    match subcommand {
        "check" => {
            let mut agent = None;
            let mut version = None;
            let mut feed = None;
            let mut repo = PathBuf::from(".");
            let mut deadline = None;
            let mut gh_repo = DEFAULT_GH_REPO.to_owned();
            let mut force = false;
            let mut offline = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--agent" => agent = Some(parse_flag(&args, &mut i, "--agent")?),
                    "--version" => {
                        let raw = parse_flag(&args, &mut i, "--version")?;
                        version = Some(Version::parse(&raw)?);
                    }
                    "--feed" => feed = Some(PathBuf::from(parse_flag(&args, &mut i, "--feed")?)),
                    "--repo" => repo = PathBuf::from(parse_flag(&args, &mut i, "--repo")?),
                    "--help" => {
                        println!("check --agent ID --feed PATH [--version VERSION] [--repo PATH] [--gh-repo OWNER/REPO] [--force] [--offline] [--smoke-deadline-unix SECONDS]\nPass the same absolute Unix cutoff to every check in a batch. Allow separate time for publication.");
                        return Ok(ExitCode::SUCCESS);
                    }
                    "--smoke-deadline-unix" => {
                        if deadline.is_some() {
                            return Err("duplicate smoke deadline".into());
                        }
                        deadline = Some(batch_deadline(
                            &parse_flag(&args, &mut i, "--smoke-deadline-unix")?,
                            Instant::now(),
                            SystemTime::now(),
                        )?);
                    }
                    "--gh-repo" => gh_repo = parse_flag(&args, &mut i, "--gh-repo")?,
                    "--force" => force = true,
                    "--offline" => offline = true,
                    other => return Err(format!("unknown flag: {other}").into()),
                }
                i += 1;
            }
            let agent = agent.ok_or("--agent is required")?;
            let feed = feed.ok_or("--feed is required")?;
            let report = run_check_command(
                &agent,
                version,
                &feed,
                &repo,
                (&gh_repo, deadline),
                force,
                offline,
            )
            .await?;
            // INVARIANT: Structured JSON output parsed by the cloud verdict trigger.
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(report.status.exit_code())
        }
        "withdraw" => {
            let mut agent = None;
            let mut version = None;
            let mut reason = None;
            let mut feed = None;
            let mut repo = PathBuf::from(".");
            let mut offline = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--agent" => agent = Some(parse_flag(&args, &mut i, "--agent")?),
                    "--version" => {
                        let raw = parse_flag(&args, &mut i, "--version")?;
                        version = Some(Version::parse(&raw)?);
                    }
                    "--reason" => reason = Some(parse_flag(&args, &mut i, "--reason")?),
                    "--feed" => feed = Some(PathBuf::from(parse_flag(&args, &mut i, "--feed")?)),
                    "--repo" => repo = PathBuf::from(parse_flag(&args, &mut i, "--repo")?),
                    "--offline" => offline = true,
                    other => return Err(format!("unknown flag: {other}").into()),
                }
                i += 1;
            }
            let agent = agent.ok_or("--agent is required")?;
            let version = version.ok_or("--version is required")?;
            let reason = reason.ok_or("--reason is required")?;
            let feed = feed.ok_or("--feed is required")?;
            verify_clean_origin_main(&repo)?;
            let target = agent_target(&agent)?;
            let published = fetch_published_feed().await;
            let file = FeedFile {
                path: &feed,
                published: &published,
                offline,
            };
            let serial = record_withdrawal(file, &target.id, version.clone(), reason)?;
            // INVARIANT: Structured JSON output parsed by release tooling.
            println!(
                "{}",
                serde_json::json!({"status": "withdrawn", "agent": target.id, "version": version.to_string(), "serial": serial})
            );
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown subcommand: {other}").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_engine::engine::coding_agent_updates::verdicts::SCHEMA;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    fn make_clean_checkout() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin.git");
        let work = dir.path().join("work");
        fs::create_dir_all(&origin).unwrap();
        fs::create_dir_all(&work).unwrap();
        git(&origin, &["init", "--bare", "-b", "main"]);
        git(&work, &["init", "-b", "main"]);
        fs::write(work.join("README.md"), "hello\n").unwrap();
        git(&work, &["add", "README.md"]);
        git(&work, &["commit", "-m", "init"]);
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&work, &["push", "-u", "origin", "main"]);
        (dir, work)
    }

    fn sample_artifacts() -> BTreeMap<String, ArtifactDigest> {
        BTreeMap::from([
            (
                "darwin-arm64".into(),
                ArtifactDigest {
                    sha256: "a".repeat(64),
                    size_bytes: 4096,
                },
            ),
            (
                "linux-x64".into(),
                ArtifactDigest {
                    sha256: "b".repeat(64),
                    size_bytes: 8192,
                },
            ),
        ])
    }

    fn sample_feed(serial: u64) -> Feed {
        Feed {
            schema: SCHEMA,
            serial,
            issued_at: Utc::now(),
            agents: BTreeMap::new(),
        }
    }

    fn published_feed(feed: Feed) -> PublishedFeed {
        let raw_bytes = serde_json::to_vec(&feed).unwrap();
        Ok(VerifiedPublishedFeed { feed, raw_bytes })
    }

    fn local_feed(feed: Feed) -> LocalFeed {
        let raw_bytes = serde_json::to_vec(&feed).unwrap();
        LocalFeed { feed, raw_bytes }
    }

    fn read_feed(path: &Path) -> Feed {
        read_local_feed(path).unwrap().unwrap().feed
    }

    #[test]
    fn starting_feed_reconciles_serials_and_rejects_conflicts() {
        let remote = sample_feed(10);
        let published = published_feed(remote.clone());
        let mut pretty_bytes = serde_json::to_vec_pretty(&remote).unwrap();
        pretty_bytes.push(b'\n');
        let reformatted_same_serial = LocalFeed {
            feed: remote.clone(),
            raw_bytes: pretty_bytes,
        };
        for (local, expected_serial, has_published_bytes, has_notice) in [
            (None, 10, true, true),
            (Some(local_feed(sample_feed(9))), 10, true, true),
            (Some(reformatted_same_serial), 10, true, true),
            (Some(local_feed(remote.clone())), 10, false, false),
            (Some(local_feed(sample_feed(11))), 11, false, false),
        ] {
            let starting = select_starting_feed(local, &published, false).unwrap();
            assert_eq!(starting.feed.serial, expected_serial);
            assert_eq!(starting.published_bytes.is_some(), has_published_bytes);
            assert_eq!(starting.notice.is_some(), has_notice);
        }
        let mut conflicting = remote;
        conflicting.agents.insert("pi".into(), Default::default());
        let error =
            select_starting_feed(Some(local_feed(conflicting)), &published, false).unwrap_err();
        assert!(error.to_string().contains("same serial"));
    }

    #[test]
    fn unavailable_or_invalid_published_feed_fails_closed_without_offline_flag() {
        let document = serde_json::to_vec(&sample_feed(10)).unwrap();
        let invalid = verify_published_feed(&document, b"tampered minisign signature");
        assert!(invalid.is_err());
        assert!(select_starting_feed(None, &invalid, false).is_err());
        assert!(select_starting_feed(None, &invalid, true).is_err());

        let local = local_feed(sample_feed(9));
        let refused = select_starting_feed(Some(local.clone()), &invalid, false).unwrap_err();
        assert!(refused.to_string().contains("--offline"));

        let fallback = select_starting_feed(Some(local.clone()), &invalid, true).unwrap();
        assert_eq!(fallback.feed, local.feed);
        assert!(fallback.published_bytes.is_none());
        assert!(fallback.notice.unwrap().starts_with("WARNING:"));
    }

    #[test]
    fn noop_check_syncs_stale_and_missing_local_feed_bytes_verbatim() {
        let (_tmp, repo) = make_clean_checkout();
        let artifacts = sample_artifacts();
        let mut remote = sample_feed(20);
        let entry = remote.agents.entry("claude-code".into()).or_default();
        entry.latest_upstream = Some(Version::new(2, 0, 0));
        entry.verified.push(Verdict {
            version: Version::new(2, 0, 0),
            protocol_revision: 1,
            artifacts: artifacts.clone(),
        });
        let compact_bytes = serde_json::to_vec(&remote).unwrap();
        let published = Ok(VerifiedPublishedFeed {
            feed: remote.clone(),
            raw_bytes: compact_bytes.clone(),
        });
        let dir = tempfile::tempdir().unwrap();

        for (name, prior_feed) in [
            ("missing", None),
            ("stale", Some(sample_feed(19))),
            ("reformatted-same-serial", Some(remote)),
        ] {
            let path = dir.path().join(name);
            if let Some(feed) = prior_feed {
                write_feed_atomic(&path, &feed).unwrap();
            }
            let file = FeedFile {
                path: &path,
                published: &published,
                offline: false,
            };
            record_latest_upstream(file, "claude-code", &Version::new(2, 0, 0)).unwrap();
            let report = evaluate_and_record(
                &repo,
                file,
                VerdictCandidate {
                    agent: "claude-code".into(),
                    version: Version::new(2, 0, 0),
                    protocol_revision: 1,
                    artifacts: artifacts.clone(),
                },
                false,
                || panic!("already-verified release must not rerun drift check"),
                || panic!("already-verified release must not rerun smoke check"),
            )
            .unwrap();
            assert_eq!(report.status, CheckStatus::AlreadyVerified);
            assert_eq!(report.serial, Some(20));
            assert_eq!(fs::read(&path).unwrap(), compact_bytes);
            let synced = read_feed(&path);
            assert_eq!(synced.serial, 20);
            assert_eq!(synced.agents["claude-code"].verified.len(), 1);
        }
    }

    #[test]
    fn withdrawal_starts_above_published_serial_and_keeps_existing_withdrawals() {
        let mut remote = sample_feed(10);
        remote
            .agents
            .entry("pi".into())
            .or_default()
            .withdrawn
            .push(Withdrawal {
                version: Version::new(1, 0, 0),
                reason: "existing withdrawal".into(),
            });
        let published = published_feed(remote);
        let dir = tempfile::tempdir().unwrap();
        for (name, prior_serial) in [("missing", None), ("stale", Some(9))] {
            let path = dir.path().join(name);
            if let Some(serial) = prior_serial {
                write_feed_atomic(&path, &sample_feed(serial)).unwrap();
            }
            let file = FeedFile {
                path: &path,
                published: &published,
                offline: false,
            };
            let serial =
                record_withdrawal(file, "pi", Version::new(1, 0, 1), "new withdrawal".into())
                    .unwrap();
            assert_eq!(serial, 11);
            let feed = read_feed(&path);
            assert_eq!(feed.serial, 11);
            assert_eq!(feed.agents["pi"].withdrawn.len(), 2);
        }
    }

    #[test]
    fn latest_observation_is_monotonic_and_does_not_verify_a_release() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("verdicts.json");
        let published = published_feed(sample_feed(10));
        let file = FeedFile {
            path: &path,
            published: &published,
            offline: false,
        };
        for patch in [1, 1, 0, 2] {
            record_latest_upstream(file, "codex", &Version::new(1, 0, patch)).unwrap();
        }
        let feed = read_feed(&path);
        assert_eq!(feed.serial, 12);
        assert_eq!(
            feed.agents["codex"].latest_upstream,
            Some(Version::new(1, 0, 2))
        );
        assert!(feed.agents["codex"].verified.is_empty());
    }

    #[test]
    fn clean_checkout_gate_refuses_dirty_trees_and_unmerged_commits() {
        let (_tmp, repo) = make_clean_checkout();
        assert!(verify_clean_origin_main(&repo).is_ok());

        fs::write(repo.join("dirty.txt"), "x").unwrap();
        assert!(verify_clean_origin_main(&repo).is_err());
        fs::remove_file(repo.join("dirty.txt")).unwrap();
        assert!(verify_clean_origin_main(&repo).is_ok());

        fs::write(repo.join("ahead.txt"), "y").unwrap();
        git(&repo, &["add", "ahead.txt"]);
        git(&repo, &["commit", "-m", "ahead"]);
        assert!(verify_clean_origin_main(&repo).is_err());
    }

    #[test]
    fn drift_exit_codes_and_failed_macos_smoke_never_record_a_verdict() {
        let (_tmp, repo) = make_clean_checkout();
        let feed_dir = tempfile::tempdir().unwrap();
        let feed_path = feed_dir.path().join("verdicts.json");
        let published = published_feed(sample_feed(10));
        let file = FeedFile {
            path: &feed_path,
            published: &published,
            offline: false,
        };

        let drift = evaluate_and_record(
            &repo,
            file,
            VerdictCandidate {
                agent: "claude-code".into(),
                version: Version::new(2, 0, 0),
                protocol_revision: 1,
                artifacts: sample_artifacts(),
            },
            false,
            || Ok((DriftOutcome::Drift, "DRIFT first".into())),
            || panic!("macos smoke must not run after drift"),
        )
        .unwrap();
        assert_eq!(drift.status, CheckStatus::Drift);
        let synced = read_feed(&feed_path);
        assert_eq!(synced.serial, 10);
        assert!(synced.agents.is_empty());

        let unknown = evaluate_and_record(
            &repo,
            file,
            VerdictCandidate {
                agent: "claude-code".into(),
                version: Version::new(2, 0, 0),
                protocol_revision: 1,
                artifacts: sample_artifacts(),
            },
            false,
            || Ok((DriftOutcome::Unknown, "UNKNOWN timeout".into())),
            || panic!("macos smoke must not run after unknown"),
        )
        .unwrap();
        assert_eq!(unknown.status, CheckStatus::Unknown);
        let synced = read_feed(&feed_path);
        assert_eq!(synced.serial, 10);
        assert!(synced.agents.is_empty());

        for detail in [
            "queue deadline",
            "execution deadline",
            "capacity exhausted",
            "GitHub API",
        ] {
            let smoke_fail = evaluate_and_record(
                &repo,
                file,
                VerdictCandidate {
                    agent: "claude-code".into(),
                    version: Version::new(2, 0, 0),
                    protocol_revision: 1,
                    artifacts: sample_artifacts(),
                },
                false,
                || Ok((DriftOutcome::InStep, "IN STEP".into())),
                || Err(detail.into()),
            )
            .unwrap();
            assert_eq!(smoke_fail.status.exit_code(), ExitCode::from(3));
            let json = serde_json::to_value(smoke_fail).unwrap();
            assert_eq!(json["status"], "macos-smoke-failed");
            assert_eq!(json["detail"], detail);
        }
        let synced = read_feed(&feed_path);
        assert_eq!(synced.serial, 10);
        assert!(synced.agents.is_empty());
    }

    #[test]
    fn passing_drift_and_macos_smoke_records_verdict_and_subsequent_run_is_idempotent() {
        let (_tmp, repo) = make_clean_checkout();
        let feed_dir = tempfile::tempdir().unwrap();
        let feed_path = feed_dir.path().join("verdicts.json");
        let published = published_feed(sample_feed(10));
        let file = FeedFile {
            path: &feed_path,
            published: &published,
            offline: false,
        };
        let artifacts = sample_artifacts();

        let first = evaluate_and_record(
            &repo,
            file,
            VerdictCandidate {
                agent: "claude-code".into(),
                version: Version::new(2, 0, 0),
                protocol_revision: 1,
                artifacts: artifacts.clone(),
            },
            false,
            || Ok((DriftOutcome::InStep, "IN STEP".into())),
            || Ok(()),
        )
        .unwrap();
        assert_eq!(first.status, CheckStatus::Verified);
        assert_eq!(first.serial, Some(11));

        let feed = read_feed(&feed_path);
        assert_eq!(feed.serial, 11);
        assert_eq!(feed.agents["claude-code"].verified.len(), 1);
        assert_eq!(feed.agents["claude-code"].verified[0].artifacts, artifacts);

        let second = evaluate_and_record(
            &repo,
            file,
            VerdictCandidate {
                agent: "claude-code".into(),
                version: Version::new(2, 0, 0),
                protocol_revision: 1,
                artifacts,
            },
            false,
            || panic!("already-verified release must not rerun drift check"),
            || panic!("already-verified release must not rerun smoke check"),
        )
        .unwrap();
        assert_eq!(second.status, CheckStatus::AlreadyVerified);
        assert_eq!(second.serial, Some(11));

        let serial = record_withdrawal(
            file,
            "claude-code",
            Version::new(2, 0, 0),
            "Sessions hang".into(),
        )
        .unwrap();
        assert_eq!(serial, 12);
        let after = read_feed(&feed_path);
        assert_eq!(after.agents["claude-code"].withdrawn.len(), 1);

        let withdrawn_report = evaluate_and_record(
            &repo,
            file,
            VerdictCandidate {
                agent: "claude-code".into(),
                version: Version::new(2, 0, 0),
                protocol_revision: 1,
                artifacts: sample_artifacts(),
            },
            true,
            || panic!("withdrawn release must not rerun drift check"),
            || panic!("withdrawn release must not rerun smoke check"),
        )
        .unwrap();
        assert_eq!(withdrawn_report.status, CheckStatus::Withdrawn);
        assert_eq!(withdrawn_report.serial, Some(12));
        assert_eq!(withdrawn_report.detail.as_deref(), Some("Sessions hang"));
    }

    #[test]
    fn smoke_dispatch_retries_twice_and_returns_the_last_error() {
        let mut attempts = 0;
        let mut lookups = 0;
        let mut waits = Vec::new();
        let error = dispatch_smoke(
            || {
                attempts += 1;
                Err(format!("dispatch error {attempts}").into())
            },
            || {
                lookups += 1;
                Ok(None)
            },
            |delay| waits.push(delay.as_secs()),
        )
        .unwrap_err();
        assert_eq!(attempts, 3);
        assert_eq!(lookups, 3);
        assert_eq!(waits, [5, 15, 5]);
        assert_eq!(error.to_string(), "dispatch error 3");
    }

    #[test]
    fn smoke_dispatch_adopts_existing_run_before_retrying() {
        let mut attempts = 0;
        let run_id = dispatch_smoke(
            || {
                attempts += 1;
                Err("connection reset after GitHub accepted dispatch".into())
            },
            || Ok(Some(777)),
            |_| {},
        )
        .unwrap();
        assert_eq!(attempts, 1);
        assert_eq!(run_id, Some(777));
    }

    #[test]
    fn smoke_dispatch_recovers_correlated_run_after_final_attempt_error() {
        let mut attempts = 0;
        let mut lookups = 0;
        let run_id = dispatch_smoke(
            || {
                attempts += 1;
                Err(format!("dispatch error {attempts}").into())
            },
            || {
                lookups += 1;
                if lookups == 3 {
                    Ok(Some(999))
                } else {
                    Ok(None)
                }
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(attempts, 3);
        assert_eq!(lookups, 3);
        assert_eq!(run_id, Some(999));
    }

    #[test]
    fn smoke_dispatch_does_not_redispatch_when_run_list_fails() {
        let mut attempts = 0;
        let mut lookups = 0;
        let error = dispatch_smoke(
            || {
                attempts += 1;
                Err("dispatch timed out".into())
            },
            || {
                lookups += 1;
                Err(LookupError::Transient("gh run list 502".into()))
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(attempts, 1);
        assert_eq!(lookups, 3);
        assert!(error.to_string().contains("dispatch timed out"));
        assert!(error.to_string().contains("gh run list 502"));

        let mut fatal_attempts = 0;
        let fatal = dispatch_smoke(
            || {
                fatal_attempts += 1;
                Err("dispatch timed out".into())
            },
            || Err(LookupError::Fatal("invalid json".into())),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(fatal_attempts, 1);
        assert_eq!(fatal.to_string(), "invalid json");
    }

    #[test]
    fn smoke_dispatch_recovers_run_after_transient_lookup_error() {
        let mut attempts = 0;
        let mut lookups = 0;
        let mut waits = Vec::new();
        let run_id = dispatch_smoke(
            || {
                attempts += 1;
                Err(format!("dispatch error {attempts}").into())
            },
            || {
                lookups += 1;
                match lookups {
                    1 => Ok(None),
                    2 => Err(LookupError::Transient("gh run list 502".into())),
                    3 => Ok(Some(888)),
                    _ => unreachable!(),
                }
            },
            |delay| waits.push(delay.as_secs()),
        )
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(lookups, 3);
        assert_eq!(waits, [5, 15, 5]);
        assert_eq!(run_id, Some(888));

        let mut clear_attempts = 0;
        let mut clear_lookups = 0;
        let cleared = dispatch_smoke(
            || {
                clear_attempts += 1;
                Err("dispatch timed out".into())
            },
            || {
                clear_lookups += 1;
                if clear_lookups < 3 {
                    Err(LookupError::Transient("gh run list 502".into()))
                } else {
                    Ok(None)
                }
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(clear_attempts, 1);
        assert_eq!(clear_lookups, 3);
        assert_eq!(cleared.to_string(), "dispatch timed out");
    }

    #[test]
    fn smoke_run_polling_surfaces_decode_errors_and_transient_list_errors() {
        let mut calls = 0;
        let fatal = poll_for_dispatched_run(
            || {
                calls += 1;
                Err(LookupError::Fatal("malformed gh json".into()))
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(calls, 1);
        assert_eq!(fatal.to_string(), "malformed gh json");

        let transient = poll_for_dispatched_run(
            || Err(LookupError::Transient("gh run list unavailable".into())),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(transient.to_string(), "gh run list unavailable");
    }

    fn smoke_run_json(status: &str, conclusion: Option<&str>) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "databaseId": 42, "attempt":1, "displayTitle":"expected",
            "createdAt": Utc::now(),
            "status": status,
            "conclusion": conclusion,
        }))
        .unwrap()
    }

    fn fake_smoke<'a>(clock: &'a dyn Fn() -> Instant, sleep: &'a dyn Fn(Duration)) -> Smoke<'a> {
        Smoke {
            deadline: clock() + SMOKE_LIMIT,
            now: clock,
            sleep,
            execute: &|_, _| unreachable!(),
        }
    }

    #[test]
    fn delayed_runner_can_still_pass() {
        let start = Instant::now();
        let clock = std::cell::Cell::new(start);
        let sleep = |delay| clock.set(clock.get() + delay);
        let now = || clock.get();
        let smoke = fake_smoke(&now, &sleep);
        assert_eq!(
            smoke
                .wait(42, "expected", Utc::now(), || Ok(
                    match (clock.get() - start).as_secs() {
                        0..=952 => smoke_run_json("queued", None),
                        953..=997 => smoke_run_json("in_progress", None),
                        _ => smoke_run_json("completed", Some("success")),
                    }
                ))
                .unwrap(),
            "success"
        );
        assert_eq!((clock.get() - start).as_secs(), 1000);
    }

    #[test]
    fn stale_or_late_success_is_never_proof() {
        let clock = std::cell::Cell::new(Instant::now());
        let now = || clock.get();
        let smoke = fake_smoke(&now, &|_| unreachable!());
        for (key, value) in [
            ("attempt", serde_json::json!(2)),
            ("databaseId", 43.into()),
            ("displayTitle", "old".into()),
            ("createdAt", "2000-01-01T00:00:00Z".into()),
        ] {
            let mut run: serde_json::Value =
                serde_json::from_slice(&smoke_run_json("completed", Some("success"))).unwrap();
            run[key] = value;
            assert!(smoke
                .wait(
                    42,
                    "expected",
                    Utc::now() - chrono::Duration::seconds(5),
                    || Ok(serde_json::to_vec(&run).unwrap())
                )
                .is_err());
        }
        assert!(smoke
            .wait(42, "expected", Utc::now(), || {
                clock.set(smoke.deadline);
                Ok(smoke_run_json("completed", Some("success")))
            })
            .is_err());
    }

    fn capacity_job() -> serde_json::Value {
        serde_json::json!({"total_count":1,"jobs":[{"id":9,"run_id":42,"run_attempt":1,
            "name":"macOS arm64 launch check (pi 1.11.0)","status":"completed","conclusion":"cancelled",
            "runner_id":0,"runner_name":"","steps":[]}]})
    }

    #[test]
    fn incomplete_capacity_evidence_never_allows_retry() {
        let request = SmokeRequest {
            repo: "owner/repo",
            agent: "pi",
            version: &Version::new(1, 11, 0),
            url: "url",
            digest: "digest",
        };
        for (field, value) in [
            ("steps", serde_json::json!([{"name":"Launch"}])),
            ("steps", serde_json::Value::Null),
            ("runner_id", 1.into()),
            ("runner_name", "runner".into()),
            ("run_attempt", 2.into()),
            ("run_id", 43.into()),
            ("conclusion", "failure".into()),
            ("name", "other".into()),
        ] {
            let mut jobs = capacity_job();
            jobs["jobs"][0][field] = value;
            assert!(!Smoke::capacity_loss(&request, 42, |path| {
                assert!(path.ends_with("/jobs"));
                Ok(serde_json::to_vec(&jobs).unwrap())
            })
            .unwrap());
        }
        for annotations in [
            b"[]".as_slice(),
            br#"[{"message":"cancelled"}]"#,
            b"invalid",
        ] {
            let result = Smoke::capacity_loss(&request, 42, |path| {
                Ok(if path.ends_with("/jobs") {
                    serde_json::to_vec(&capacity_job()).unwrap()
                } else {
                    annotations.to_vec()
                })
            });
            assert!(!matches!(result, Ok(true)));
        }
    }

    #[test]
    fn capacity_recovery_uses_fresh_proof_and_one_budget() {
        use std::cell::{Cell, RefCell};
        for scenario in [
            "success",
            "long queue",
            "capacity",
            "stale",
            "launch failure",
            "api error",
            "execution",
            "cancelled",
        ] {
            let start = Instant::now();
            let clock = Cell::new(start);
            let titles = RefCell::new(Vec::<String>::new());
            let execute = |cmd: Command, _limit: Duration| -> Result<Vec<u8>, Error> {
                let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
                let mut titles = titles.borrow_mut();
                let second = titles.len() == 2;
                let elapsed = (clock.get() - start).as_secs();
                let id = if second { 43 } else { 42 };
                let mut run = serde_json::json!({
                    "databaseId":id, "attempt":1, "displayTitle":titles.last(),
                    "createdAt":Utc::now(), "status":"queued", "conclusion":null
                });
                let response = match args[..2] {
                    ["workflow", "run"] => {
                        assert!(
                            args.contains(&"sha256=digest") && args.contains(&"artifact_url=url")
                        );
                        let uuid = args
                            .last()
                            .unwrap()
                            .strip_prefix("correlation_id=")
                            .unwrap();
                        let title = format!("macOS launch check (pi 1.11.0) [{uuid}]");
                        assert!(!titles.contains(&title));
                        titles.push(title);
                        return Ok(vec![]);
                    }
                    ["run", "list"] => serde_json::json!([run]),
                    ["run", "view"] => {
                        assert_eq!(args[2], id.to_string());
                        if elapsed >= 901 {
                            run["status"] = "completed".into();
                            run["conclusion"] = "failure".into();
                            match scenario {
                                "cancelled" => run["conclusion"] = "cancelled".into(),
                                "execution" => run["status"] = "in_progress".into(),
                                "long queue" if second => run["status"] = "queued".into(),
                                "success" | "stale" if second => {
                                    run["conclusion"] = "success".into();
                                    if scenario == "stale" {
                                        run["displayTitle"] = titles[0].clone().into();
                                    }
                                }
                                _ => {}
                            }
                        }
                        run
                    }
                    ["api", path] if path.ends_with("/jobs") => {
                        if scenario == "api error" {
                            return Err("unavailable".into());
                        }
                        let mut jobs = capacity_job();
                        jobs["jobs"][0]["run_id"] = id.into();
                        if scenario == "launch failure" {
                            jobs["jobs"][0]["steps"] = serde_json::json!([{"name":"launch"}]);
                        }
                        jobs
                    }
                    ["api", "repos/owner/repo/check-runs/9/annotations"] => {
                        serde_json::json!([{"message":NO_RUNNER}])
                    }
                    _ => panic!("{args:?}"),
                };
                Ok(serde_json::to_vec(&response).unwrap())
            };
            let sleep = |delay| clock.set(clock.get() + delay);
            let now = || clock.get();
            let smoke = Smoke {
                execute: &execute,
                ..fake_smoke(&now, &sleep)
            };
            let result = smoke.run(
                &SmokeRequest {
                    repo: "owner/repo",
                    agent: "pi",
                    version: &Version::new(1, 11, 0),
                    url: "url",
                    digest: "digest",
                },
                "test",
            );
            assert_eq!(
                titles.borrow().len(),
                if matches!(scenario, "success" | "long queue" | "capacity" | "stale") {
                    2
                } else {
                    1
                }
            );
            let reason = match scenario {
                "success" => {
                    result.unwrap();
                    continue;
                }
                "long queue" => "queue deadline",
                "execution" => "execution deadline",
                "capacity" => "capacity exhausted",
                "stale" => "unexpected identity",
                "api error" => "GitHub API",
                _ => "finished with conclusion",
            };
            assert!(result.unwrap_err().to_string().contains(reason));
            assert!(clock.get() <= smoke.deadline);
        }
    }

    #[test]
    fn checks_share_the_batch_cutoff() {
        let start = Instant::now();
        let wall = SystemTime::UNIX_EPOCH;
        let elapsed = Duration::from_secs(2041);
        let end = batch_deadline("2100", start, wall).unwrap();
        assert_eq!(
            end,
            batch_deadline("2100", start + elapsed, wall + elapsed).unwrap()
        );
        assert!(batch_deadline("bad", start, wall).is_err());
        let clock = std::cell::Cell::new(start + elapsed);
        let now = || clock.get();
        let smoke = Smoke {
            deadline: end,
            ..fake_smoke(&now, &|_| unreachable!())
        };
        assert!(smoke
            .run(
                &SmokeRequest {
                    repo: "owner/repo",
                    agent: "pi",
                    version: &Version::new(1, 11, 0),
                    url: "url",
                    digest: "digest"
                },
                "test"
            )
            .is_err());
        assert_eq!(batch_deadline("1", start, wall + elapsed).unwrap(), start);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hung_command_is_bounded() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        assert!(bounded_output(cmd, Duration::from_millis(50))
            .unwrap_err()
            .to_string()
            .contains("timed out"));
    }

    #[test]
    fn smoke_poll_resets_error_streak_but_does_not_retry_a_failed_conclusion() {
        let mut views = 0;
        let error = fake_smoke(&Instant::now, &|_| {})
            .wait(42, "expected", Utc::now(), || {
                views += 1;
                match views {
                    6 => Ok(smoke_run_json("in_progress", None)),
                    12 => Ok(smoke_run_json("completed", Some("failure"))),
                    _ => Err("temporary GitHub error".into()),
                }
            })
            .unwrap();
        assert_eq!(views, 12);
        assert_eq!(error, "failure");
    }

    #[test]
    fn smoke_poll_stops_after_too_many_consecutive_errors() {
        let mut views = 0;
        let error = fake_smoke(&Instant::now, &|_| {})
            .wait(42, "expected", Utc::now(), || {
                views += 1;
                Err(format!("GitHub view error {views}").into())
            })
            .unwrap_err();
        assert_eq!(views, 6);
        assert_eq!(error.to_string(), "GitHub view error 6");
    }

    #[test]
    fn dispatched_smoke_run_matching_requires_exact_correlation_title() {
        let now = Utc::now();
        let started_at = now - chrono::Duration::seconds(5);
        let target_title = expected_smoke_run_title("codex", &Version::new(0, 121, 0), "corr-2");
        let runs = vec![
            GhRun {
                database_id: 101,
                display_title: expected_smoke_run_title(
                    "claude-code",
                    &Version::new(2, 1, 0),
                    "corr-1",
                ),
                created_at: now,
                status: "queued".into(),
                conclusion: None,
            },
            GhRun {
                database_id: 102,
                display_title: target_title.clone(),
                created_at: started_at - chrono::Duration::seconds(1),
                status: "completed".into(),
                conclusion: Some("success".into()),
            },
            GhRun {
                database_id: 103,
                display_title: target_title.clone(),
                created_at: now,
                status: "in_progress".into(),
                conclusion: None,
            },
        ];

        assert_eq!(
            find_dispatched_run(&runs, &target_title, started_at),
            Some(103)
        );
        assert_eq!(
            find_dispatched_run(
                &runs,
                &expected_smoke_run_title("codex", &Version::new(0, 121, 0), "corr-missing"),
                started_at
            ),
            None
        );
    }

    #[test]
    fn all_four_driver_targets_have_protocol_revisions_and_macos_assets() {
        for (id, binary_flag) in [
            ("claude-code", "--real"),
            ("codex", "--real"),
            ("pi", "--pi"),
            ("copilot", "--copilot"),
        ] {
            let target = agent_target(id).unwrap();
            assert_eq!(target.id, id);
            assert!(target.protocol_revision > 0);
            assert_eq!(target.binary_flag, binary_flag);
            assert!(target
                .spec
                .supported_platforms
                .contains(&target.macos_arm64_target));
            assert!(Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(target.verification_script)
                .is_file());
        }
    }

    #[test]
    fn dispatched_smoke_run_matching_prefers_passed_then_active_then_earliest() {
        let now = Utc::now();
        let started_at = now - chrono::Duration::seconds(5);
        let target_title = expected_smoke_run_title("codex", &Version::new(0, 121, 0), "corr-dup");
        let cancelled_older = GhRun {
            database_id: 199,
            display_title: target_title.clone(),
            created_at: now - chrono::Duration::seconds(1),
            status: "completed".into(),
            conclusion: Some("cancelled".into()),
        };
        let queued_duplicate = GhRun {
            database_id: 202,
            display_title: target_title.clone(),
            created_at: now + chrono::Duration::seconds(5),
            status: "queued".into(),
            conclusion: None,
        };
        let original_running = GhRun {
            database_id: 201,
            display_title: target_title.clone(),
            created_at: now,
            status: "in_progress".into(),
            conclusion: None,
        };
        assert_eq!(
            find_dispatched_run(
                &[cancelled_older.clone(), queued_duplicate.clone()],
                &target_title,
                started_at
            ),
            Some(202)
        );
        assert_eq!(
            find_dispatched_run(
                &[cancelled_older, queued_duplicate.clone(), original_running],
                &target_title,
                started_at
            ),
            Some(201)
        );
        let original_passed = GhRun {
            database_id: 200,
            display_title: target_title.clone(),
            created_at: now + chrono::Duration::seconds(10),
            status: "completed".into(),
            conclusion: Some("success".into()),
        };
        assert_eq!(
            find_dispatched_run(
                &[queued_duplicate, original_passed],
                &target_title,
                started_at
            ),
            Some(200)
        );
    }

    #[test]
    fn concurrent_observation_and_withdrawal_preserve_both_with_monotonic_serials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("verdicts.json");
        let published = published_feed(sample_feed(10));
        let file = FeedFile {
            path: &path,
            published: &published,
            offline: false,
        };
        record_verdict(file, "pi", Version::new(1, 0, 0), 1, sample_artifacts()).unwrap();

        let lock = lock_feed(&path).unwrap();
        let wd_serial = std::thread::scope(|scope| {
            let obs_thread = scope.spawn(|| {
                record_latest_upstream(file, "codex", &Version::new(2, 0, 0)).unwrap();
            });
            let wd_thread = scope.spawn(|| {
                record_withdrawal(file, "pi", Version::new(1, 0, 0), "regression".into()).unwrap()
            });
            drop(lock);
            obs_thread.join().unwrap();
            wd_thread.join().unwrap()
        });
        assert!(wd_serial >= 12);
        let feed = read_feed(&path);
        assert_eq!(feed.serial, 13);
        assert_eq!(
            feed.agents["codex"].latest_upstream,
            Some(Version::new(2, 0, 0))
        );
        assert_eq!(
            withdrawn_reason(&feed, "pi", &Version::new(1, 0, 0)),
            Some("regression")
        );
    }
}
