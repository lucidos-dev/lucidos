//! Producer CLI for coding-agent drift verification, verdict feed updates, and Pi contract checks.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use chrono::Utc;
use lucidos_agent_claude_code::ClaudeCodeDriver;
use lucidos_agent_codex::CodexDriver;
use lucidos_agent_pi::PiDriver;
use lucidos_agent_verdicts::{ArtifactDigest, Feed, Verdict, Withdrawal, SCHEMA};
use lucidos_engine::engine::managed_binary::{
    fetch_release_metadata, ResolvedRelease, UpstreamSpec,
};
use lucidos_engine::runtime::agent_driver::CodingAgentDriver;
use semver::Version;
use serde::{Deserialize, Serialize};

type Error = Box<dyn std::error::Error + Send + Sync>;

const DEFAULT_GH_REPO: &str = "lucidos-dev/lucidos";
const SMOKE_WORKFLOW: &str = "agent-release-smoke.yml";
const PI_RELEASES_API: &str = "https://api.github.com/repos/earendil-works/pi/releases";
const PI_DOWNLOAD_BASE: &str = "https://github.com/earendil-works/pi/releases/download";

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

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum PiCheckStatus {
    UpToDate,
    BumpReady,
    ContractFailed,
}

#[derive(Debug, Serialize)]
struct PiCheckReport {
    status: PiCheckStatus,
    pinned_version: String,
    latest_version: String,
    notice: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    fake_drift_ok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

struct AgentTarget {
    id: String,
    spec: &'static UpstreamSpec,
    protocol_revision: u32,
    macos_arm64_target: &'static str,
    drift_script_rel: &'static str,
}

fn agent_target(agent: &str) -> Result<AgentTarget, Error> {
    let claude = ClaudeCodeDriver::new();
    let codex = CodexDriver::new();
    let (driver, macos_arm64_target, drift_script_rel): (&dyn CodingAgentDriver, _, _) = match agent
    {
        "claude-code" => (
            &claude,
            "darwin-arm64",
            "crates/lucidos-app/e2e/fake-claude-code/drift-check.mjs",
        ),
        "codex" => (
            &codex,
            "aarch64-apple-darwin",
            "crates/lucidos-app/e2e/fake-codex/drift-check.mjs",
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
        drift_script_rel,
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

fn run_drift_script(script: &Path, real_binary: &Path) -> Result<(DriftOutcome, String), Error> {
    let output = Command::new("node")
        .arg(script)
        .arg("--real")
        .arg(real_binary)
        .output()?;
    let combined = combine_output(&output.stdout, &output.stderr);
    match output.status.code() {
        Some(0) => Ok((DriftOutcome::InStep, combined)),
        Some(1) => Ok((DriftOutcome::Drift, combined)),
        Some(2) => Ok((DriftOutcome::Unknown, combined)),
        other => {
            Err(format!("drift check exited with unexpected status {other:?}: {combined}").into())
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

fn resolve_github_token() -> Result<String, Error> {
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
    let output = Command::new("gh")
        .args(["auth", "token", "-h", "github.com", "-u", account.trim()])
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "gh auth token failed for {}: {}",
            account.trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if token.is_empty() {
        return Err("gh auth token returned an empty token".into());
    }
    Ok(token)
}

#[derive(Deserialize)]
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
    runs.iter()
        .find(|run| run.created_at >= started_at && run.display_title == expected_title)
        .map(|run| run.database_id)
}

fn run_macos_smoke_on_github(
    gh_repo: &str,
    agent: &str,
    version: &Version,
    artifact_url: &str,
    sha256: &str,
) -> Result<(), Error> {
    let token = resolve_github_token()?;
    let correlation_id = uuid::Uuid::new_v4().to_string();
    let expected_title = expected_smoke_run_title(agent, version, &correlation_id);
    let started_at = Utc::now() - chrono::Duration::seconds(5);
    let dispatch = Command::new("gh")
        .env("GH_TOKEN", &token)
        .args([
            "workflow",
            "run",
            SMOKE_WORKFLOW,
            "--repo",
            gh_repo,
            "--ref",
            "main",
            "-f",
            &format!("agent={agent}"),
            "-f",
            &format!("version={version}"),
            "-f",
            &format!("artifact_url={artifact_url}"),
            "-f",
            &format!("sha256={sha256}"),
            "-f",
            &format!("correlation_id={correlation_id}"),
        ])
        .output()?;
    if !dispatch.status.success() {
        return Err(format!(
            "gh workflow run failed: {}",
            combine_output(&dispatch.stdout, &dispatch.stderr)
        )
        .into());
    }

    let mut run_id = None;
    for _ in 0..24 {
        std::thread::sleep(Duration::from_secs(5));
        let list = Command::new("gh")
            .env("GH_TOKEN", &token)
            .args([
                "run",
                "list",
                "--repo",
                gh_repo,
                "--workflow",
                SMOKE_WORKFLOW,
                "--event",
                "workflow_dispatch",
                "--limit",
                "20",
                "--json",
                "databaseId,displayTitle,createdAt,status,conclusion",
            ])
            .output()?;
        if !list.status.success() {
            continue;
        }
        let runs: Vec<GhRun> = serde_json::from_slice(&list.stdout)?;
        if let Some(found) = find_dispatched_run(&runs, &expected_title, started_at) {
            run_id = Some(found);
            break;
        }
    }
    let Some(run_id) = run_id else {
        return Err("dispatched macOS launch check run did not appear on GitHub".into());
    };

    for _ in 0..72 {
        let view = Command::new("gh")
            .env("GH_TOKEN", &token)
            .args([
                "run",
                "view",
                &run_id.to_string(),
                "--repo",
                gh_repo,
                "--json",
                "databaseId,displayTitle,createdAt,status,conclusion",
            ])
            .output()?;
        if !view.status.success() {
            return Err(format!(
                "gh run view {run_id} failed: {}",
                combine_output(&view.stdout, &view.stderr)
            )
            .into());
        }
        let run: GhRun = serde_json::from_slice(&view.stdout)?;
        if run.status == "completed" {
            if run.conclusion.as_deref() == Some("success") {
                return Ok(());
            }
            return Err(format!(
                "macOS launch check run {run_id} finished with conclusion {:?}",
                run.conclusion
            )
            .into());
        }
        std::thread::sleep(Duration::from_secs(10));
    }
    Err(format!("timed out waiting for macOS launch check run {run_id}").into())
}

fn load_or_init_feed(path: &Path) -> Result<Feed, Error> {
    if !path.exists() {
        return Ok(Feed {
            schema: SCHEMA,
            serial: 0,
            issued_at: Utc::now(),
            agents: BTreeMap::new(),
        });
    }
    let bytes = fs::read(path)?;
    let feed: Feed = serde_json::from_slice(&bytes)?;
    if feed.schema != SCHEMA {
        return Err(format!("unsupported feed schema {}", feed.schema).into());
    }
    Ok(feed)
}

fn write_feed_atomic(path: &Path, feed: &Feed) -> Result<(), Error> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut bytes = serde_json::to_vec_pretty(feed)?;
    bytes.push(b'\n');
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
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
    feed_path: &Path,
    agent: &str,
    version: Version,
    protocol_revision: u32,
    artifacts: BTreeMap<String, ArtifactDigest>,
) -> Result<u64, Error> {
    let mut feed = load_or_init_feed(feed_path)?;
    let entry = feed.agents.entry(agent.to_owned()).or_default();
    if entry.withdrawn.iter().any(|w| w.version == version) {
        return Err(format!("refusing to verify withdrawn version {version} for {agent}").into());
    }
    entry.verified.retain(|v| v.version != version);
    entry.verified.push(Verdict {
        version,
        protocol_revision,
        artifacts,
    });
    entry.verified.sort_by(|a, b| a.version.cmp(&b.version));
    feed.serial += 1;
    feed.issued_at = Utc::now();
    write_feed_atomic(feed_path, &feed)?;
    Ok(feed.serial)
}

fn record_withdrawal(
    feed_path: &Path,
    agent: &str,
    version: Version,
    reason: String,
) -> Result<u64, Error> {
    if reason.trim().is_empty() {
        return Err("withdrawal reason must not be empty".into());
    }
    let mut feed = load_or_init_feed(feed_path)?;
    let entry = feed.agents.entry(agent.to_owned()).or_default();
    entry.withdrawn.retain(|w| w.version != version);
    entry.withdrawn.push(Withdrawal { version, reason });
    entry.withdrawn.sort_by(|a, b| a.version.cmp(&b.version));
    feed.serial += 1;
    feed.issued_at = Utc::now();
    write_feed_atomic(feed_path, &feed)?;
    Ok(feed.serial)
}

struct VerdictCandidate {
    agent: String,
    version: Version,
    protocol_revision: u32,
    artifacts: BTreeMap<String, ArtifactDigest>,
}

fn evaluate_and_record<D, S>(
    repo: &Path,
    feed_path: &Path,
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
    let existing = load_or_init_feed(feed_path)?;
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
        feed_path,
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
    gh_repo: &str,
    force: bool,
) -> Result<CheckReport, Error> {
    verify_clean_origin_main(repo)?;
    let target = agent_target(agent)?;
    let host_platform = target
        .spec
        .platform
        .ok_or("current host platform is unsupported for this agent")?;
    let version = match version_arg {
        Some(version) => version,
        None => (target.spec.latest)().await?.version().clone(),
    };
    let existing = load_or_init_feed(feed_path)?;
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
    let drift_script = repo.join(target.drift_script_rel);
    let binary = installed.binary;
    let macos_url = macos_release.url().to_string();
    let macos_sha = macos_release.sha256().to_owned();

    evaluate_and_record(
        repo,
        feed_path,
        VerdictCandidate {
            agent: target.id.clone(),
            version: version.clone(),
            protocol_revision: target.protocol_revision,
            artifacts,
        },
        force,
        || run_drift_script(&drift_script, &binary),
        || run_macos_smoke_on_github(gh_repo, &target.id, &version, &macos_url, &macos_sha),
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
                },
            )
        })
        .collect()
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    size: u64,
}

fn pi_host_archive_name() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("pi-darwin-arm64.tar.gz")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("pi-darwin-x64.tar.gz")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("pi-linux-arm64.tar.gz")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("pi-linux-x64.tar.gz")
    } else {
        None
    }
}

fn parse_sha256sums(raw: &[u8], file_name: &str) -> Result<String, Error> {
    let text = std::str::from_utf8(raw)?;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        if name.trim_start_matches('*') == file_name {
            return Ok(hash.to_ascii_lowercase());
        }
    }
    Err(format!("SHA256SUMS has no entry for {file_name}").into())
}

fn evaluate_pi_contract<F>(
    pinned: &Version,
    latest: &Version,
    explicit_version: bool,
    fake_drift_ok: Option<bool>,
    run_contract: F,
) -> Result<PiCheckReport, Error>
where
    F: FnOnce() -> Result<(bool, String), Error>,
{
    if !explicit_version && latest <= pinned {
        return Ok(PiCheckReport {
            status: PiCheckStatus::UpToDate,
            pinned_version: pinned.to_string(),
            latest_version: latest.to_string(),
            notice: format!("Pi v{latest} is already pinned (v{pinned})"),
            fake_drift_ok,
            detail: None,
        });
    }
    let (passed, detail) = run_contract()?;
    if passed {
        let (status, notice) = if latest > pinned {
            (
                PiCheckStatus::BumpReady,
                format!("Pi v{latest} is ready for a pin bump"),
            )
        } else {
            (
                PiCheckStatus::UpToDate,
                format!("Pi v{latest} passed the contract suite (pinned v{pinned})"),
            )
        };
        Ok(PiCheckReport {
            status,
            pinned_version: pinned.to_string(),
            latest_version: latest.to_string(),
            notice,
            fake_drift_ok,
            detail: None,
        })
    } else {
        Ok(PiCheckReport {
            status: PiCheckStatus::ContractFailed,
            pinned_version: pinned.to_string(),
            latest_version: latest.to_string(),
            notice: format!("Pi v{latest} failed the contract suite"),
            fake_drift_ok,
            detail: Some(detail),
        })
    }
}

async fn run_check_pi_command(
    repo: &Path,
    version_arg: Option<Version>,
    check_fake: bool,
) -> Result<PiCheckReport, Error> {
    let pi_driver = PiDriver::new();
    let pi_spec = pi_driver
        .managed_install_spec()
        .ok_or("Pi driver has no managed install spec")?;
    let pinned = Version::parse(pi_spec.version)?;

    let fake_drift_ok = if check_fake {
        let output = Command::new("node")
            .arg(repo.join("crates/lucidos-app/e2e/fake-pi/drift-check.mjs"))
            .output()?;
        Some(output.status.success())
    } else {
        None
    };

    let explicit_version = version_arg.is_some();
    let route = match &version_arg {
        Some(v) => format!("tags/v{v}"),
        None => "latest".into(),
    };
    let meta =
        fetch_release_metadata(&format!("{PI_RELEASES_API}/{route}"), 2 * 1024 * 1024).await?;
    let release: GithubRelease = serde_json::from_slice(&meta)?;
    let latest = Version::parse(
        release
            .tag_name
            .strip_prefix('v')
            .ok_or("unexpected Pi release tag")?,
    )?;
    if !explicit_version && latest <= pinned {
        return evaluate_pi_contract(&pinned, &latest, false, fake_drift_ok, || {
            Ok((true, String::new()))
        });
    }

    let archive = pi_host_archive_name().ok_or("unsupported host for Pi archive")?;
    let size = release
        .assets
        .iter()
        .find(|asset| asset.name == archive)
        .map(|asset| asset.size)
        .ok_or_else(|| format!("Pi release v{latest} lacks archive {archive}"))?;
    let sums = fetch_release_metadata(
        &format!("{PI_DOWNLOAD_BASE}/v{latest}/SHA256SUMS"),
        64 * 1024,
    )
    .await?;
    let sha256 = parse_sha256sums(&sums, archive)?;
    let resolved = ResolvedRelease::new(
        latest.clone(),
        &format!("{PI_DOWNLOAD_BASE}/v{latest}/{archive}"),
        &sha256,
        size,
    )?;

    let scratch = tempfile::tempdir()?;
    let installed = pi_spec
        .layout
        .install_resolved(scratch.path(), &resolved, |_| {})
        .await?;
    let contract_script = repo.join("scripts/pi-contract/run.sh");
    let pi_bin = installed.binary;

    evaluate_pi_contract(&pinned, &latest, explicit_version, fake_drift_ok, || {
        let output = Command::new(&contract_script)
            .arg("--pi")
            .arg(&pi_bin)
            .output()?;
        Ok((
            output.status.success(),
            combine_output(&output.stdout, &output.stderr),
        ))
    })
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
        return Err("usage: lucidos-agent-verdicts <check|withdraw|check-pi> ...".into());
    };
    match subcommand {
        "check" => {
            let mut agent = None;
            let mut version = None;
            let mut feed = None;
            let mut repo = PathBuf::from(".");
            let mut gh_repo = DEFAULT_GH_REPO.to_owned();
            let mut force = false;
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
                    "--gh-repo" => gh_repo = parse_flag(&args, &mut i, "--gh-repo")?,
                    "--force" => force = true,
                    other => return Err(format!("unknown flag: {other}").into()),
                }
                i += 1;
            }
            let agent = agent.ok_or("--agent is required")?;
            let feed = feed.ok_or("--feed is required")?;
            let report = run_check_command(&agent, version, &feed, &repo, &gh_repo, force).await?;
            // INVARIANT: Structured JSON output parsed by the cloud verdict trigger.
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(match report.status {
                CheckStatus::Verified | CheckStatus::AlreadyVerified | CheckStatus::Withdrawn => {
                    ExitCode::SUCCESS
                }
                CheckStatus::Drift => ExitCode::from(1),
                CheckStatus::Unknown => ExitCode::from(2),
                CheckStatus::MacosSmokeFailed => ExitCode::from(3),
            })
        }
        "withdraw" => {
            let mut agent = None;
            let mut version = None;
            let mut reason = None;
            let mut feed = None;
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
                    other => return Err(format!("unknown flag: {other}").into()),
                }
                i += 1;
            }
            let agent = agent.ok_or("--agent is required")?;
            let version = version.ok_or("--version is required")?;
            let reason = reason.ok_or("--reason is required")?;
            let feed = feed.ok_or("--feed is required")?;
            let target = agent_target(&agent)?;
            let serial = record_withdrawal(&feed, &target.id, version.clone(), reason)?;
            // INVARIANT: Structured JSON output parsed by release tooling.
            println!(
                "{}",
                serde_json::json!({"status": "withdrawn", "agent": target.id, "version": version.to_string(), "serial": serial})
            );
            Ok(ExitCode::SUCCESS)
        }
        "check-pi" => {
            let mut repo = PathBuf::from(".");
            let mut version = None;
            let mut check_fake = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--repo" => repo = PathBuf::from(parse_flag(&args, &mut i, "--repo")?),
                    "--version" => {
                        let raw = parse_flag(&args, &mut i, "--version")?;
                        version = Some(Version::parse(&raw)?);
                    }
                    "--check-fake" => check_fake = true,
                    other => return Err(format!("unknown flag: {other}").into()),
                }
                i += 1;
            }
            let report = run_check_pi_command(&repo, version, check_fake).await?;
            // INVARIANT: Structured JSON output parsed by the cloud Pi trigger.
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(match report.status {
                PiCheckStatus::UpToDate | PiCheckStatus::BumpReady => ExitCode::SUCCESS,
                PiCheckStatus::ContractFailed => ExitCode::from(1),
            })
        }
        other => Err(format!("unknown subcommand: {other}").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                },
            ),
            (
                "linux-x64".into(),
                ArtifactDigest {
                    sha256: "b".repeat(64),
                },
            ),
        ])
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

        let drift = evaluate_and_record(
            &repo,
            &feed_path,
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
        assert!(!feed_path.exists());

        let unknown = evaluate_and_record(
            &repo,
            &feed_path,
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
        assert!(!feed_path.exists());

        let smoke_fail = evaluate_and_record(
            &repo,
            &feed_path,
            VerdictCandidate {
                agent: "claude-code".into(),
                version: Version::new(2, 0, 0),
                protocol_revision: 1,
                artifacts: sample_artifacts(),
            },
            false,
            || Ok((DriftOutcome::InStep, "IN STEP".into())),
            || Err("macos runner failed".into()),
        )
        .unwrap();
        assert_eq!(smoke_fail.status, CheckStatus::MacosSmokeFailed);
        assert!(!feed_path.exists());
    }

    #[test]
    fn passing_drift_and_macos_smoke_records_verdict_and_subsequent_run_is_idempotent() {
        let (_tmp, repo) = make_clean_checkout();
        let feed_dir = tempfile::tempdir().unwrap();
        let feed_path = feed_dir.path().join("verdicts.json");
        let artifacts = sample_artifacts();

        let first = evaluate_and_record(
            &repo,
            &feed_path,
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
        assert_eq!(first.serial, Some(1));

        let feed = load_or_init_feed(&feed_path).unwrap();
        assert_eq!(feed.serial, 1);
        assert_eq!(feed.agents["claude-code"].verified.len(), 1);
        assert_eq!(feed.agents["claude-code"].verified[0].artifacts, artifacts);

        let second = evaluate_and_record(
            &repo,
            &feed_path,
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
        assert_eq!(second.serial, Some(1));

        let serial = record_withdrawal(
            &feed_path,
            "claude-code",
            Version::new(2, 0, 0),
            "Sessions hang".into(),
        )
        .unwrap();
        assert_eq!(serial, 2);
        let after = load_or_init_feed(&feed_path).unwrap();
        assert_eq!(after.agents["claude-code"].withdrawn.len(), 1);

        let withdrawn_report = evaluate_and_record(
            &repo,
            &feed_path,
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
        assert_eq!(withdrawn_report.serial, Some(2));
        assert_eq!(withdrawn_report.detail.as_deref(), Some("Sessions hang"));
    }

    #[test]
    fn pi_mode_emits_bump_ready_or_contract_failure_and_never_touches_checkout() {
        let (_tmp, repo) = make_clean_checkout();
        let pinned = Version::new(1, 7, 0);
        let newer = Version::new(1, 8, 0);

        let ready = evaluate_pi_contract(&pinned, &newer, false, Some(true), || {
            Ok((true, String::new()))
        })
        .unwrap();
        assert_eq!(ready.status, PiCheckStatus::BumpReady);
        assert!(ready.notice.contains("ready for a pin bump"));

        let failed = evaluate_pi_contract(&pinned, &newer, false, Some(true), || {
            Ok((false, "rpc bash failed".into()))
        })
        .unwrap();
        assert_eq!(failed.status, PiCheckStatus::ContractFailed);
        assert_eq!(failed.detail.as_deref(), Some("rpc bash failed"));

        let skipped = evaluate_pi_contract(&pinned, &pinned, false, None, || {
            panic!("implicit latest <= pinned must not run contract")
        })
        .unwrap();
        assert_eq!(skipped.status, PiCheckStatus::UpToDate);

        let mut explicit_ran = false;
        let explicit_pass = evaluate_pi_contract(&pinned, &pinned, true, None, || {
            explicit_ran = true;
            Ok((true, String::new()))
        })
        .unwrap();
        assert!(explicit_ran);
        assert_eq!(explicit_pass.status, PiCheckStatus::UpToDate);
        assert!(explicit_pass.notice.contains("passed the contract suite"));

        let explicit_fail = evaluate_pi_contract(&pinned, &pinned, true, None, || {
            Ok((false, "rpc regression".into()))
        })
        .unwrap();
        assert_eq!(explicit_fail.status, PiCheckStatus::ContractFailed);
        assert_eq!(explicit_fail.detail.as_deref(), Some("rpc regression"));

        assert!(verify_clean_origin_main(&repo).is_ok());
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
    fn driver_targets_read_protocol_revision_from_the_drivers() {
        let claude = agent_target("claude-code").unwrap();
        let codex = agent_target("codex").unwrap();
        assert_eq!(
            claude.protocol_revision,
            lucidos_agent_claude_code::driver::PROTOCOL_REVISION
        );
        assert_eq!(
            codex.protocol_revision,
            lucidos_agent_codex::driver::PROTOCOL_REVISION
        );
    }
}
