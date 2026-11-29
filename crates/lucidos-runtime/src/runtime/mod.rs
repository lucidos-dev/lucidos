pub use lucidos_engine::runtime::*;

pub mod agent_profile;
pub mod browser;
mod browser_consent;
pub mod claude_code;
pub mod codex;
mod codex_app_server;
mod codex_app_server_parse;
mod codex_parse;
pub mod codex_side_question;
pub mod pi;
pub mod pi_gate;
mod pi_parse;
mod pi_profile;
pub mod pi_side_question;
pub mod python;
pub(crate) mod startup_instructions;

pub use browser::BrowserRuntime;
pub use claude_code::ClaudeCodeRuntime;
pub use codex::CodexRuntime;
pub use python::PythonRuntime;

const VERSION_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

pub async fn detect_agent_binary_with_version(
    agent: CodingAgent,
    override_path: Option<&str>,
) -> AgentBinaryStatus {
    detect_agent_binary_within(agent, override_path, VERSION_PROBE_TIMEOUT).await
}

async fn detect_agent_binary_within(
    agent: CodingAgent,
    override_path: Option<&str>,
    timeout: std::time::Duration,
) -> AgentBinaryStatus {
    let mut status = detect_agent_binary(agent, override_path);
    if let Some(binary) = version_probe_target(&status).map(std::path::PathBuf::from) {
        status.version = probe_agent_version(agent, &binary, timeout).await;
    }
    status
}

fn version_probe_target(status: &AgentBinaryStatus) -> Option<&str> {
    if !status.valid {
        return None;
    }
    status.path.as_deref()
}

/// INVARIANT: The most bytes either pipe of a `--version` probe may contribute. The answer
/// is one short line, so anything past this is a binary that is not the CLI we
/// asked for.
///
/// The cap bounds the probe in memory; the timeout alone does not.
/// `Command::output` reads each pipe to EOF. Without a cap, a streaming binary
/// would buffer output for the full 5 s across both concurrent probes.
const VERSION_PROBE_OUTPUT_LIMIT: u64 = 8 * 1024;

const VERSION_PROBE_LOG_EXCERPT: usize = 200;

/// INVARIANT: Ask a resolved coding-agent binary for its version.
///
/// Bounded in time, memory, and aftermath. `--version` on a healthy CLI answers
/// in milliseconds, but this runs on a user-facing Settings request. A wedged
/// or wrong binary must not hold it open ([`VERSION_PROBE_TIMEOUT`]). It must
/// not buffer unbounded output ([`VERSION_PROBE_OUTPUT_LIMIT`]). It must not
/// outlive the request (`kill_on_drop` reaps the child on drop).
///
/// Every failure branch degrades to `None` and logs the reason. That is an
/// absence, not a swallowed error: the Settings section's contract is WHICH
/// binary runs, which `AgentBinaryStatus` reports in full either way, and the
/// version is additive. Reporting "unknown" or a placeholder version instead
/// would be exactly the silent default the no-silent-defaults rule bans.
pub(crate) async fn probe_agent_version(
    agent: CodingAgent,
    binary: &std::path::Path,
    timeout: std::time::Duration,
) -> Option<String> {
    probe_agent_version_command(
        agent,
        binary,
        timeout,
        &mut tokio::process::Command::new(binary),
    )
    .await
}

async fn probe_agent_version_command(
    agent: CodingAgent,
    binary: &std::path::Path,
    timeout: std::time::Duration,
    cmd: &mut tokio::process::Command,
) -> Option<String> {
    let label = agent.as_str();
    let shown = binary.display();
    cmd.arg("--version")
        // INVARIANT: stdin is the one stdio tokio does NOT set for us, so closing it here
        // is load-bearing: a binary that isn't the CLI we think it is would
        // otherwise sit reading the engine's own stdin until the timeout.
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            crate::log_legacy!("[AgentBinary] {label}: `{shown} --version` failed to run: {e}");
            return None;
        }
    };
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let out_ctx = format!("{label}: `{shown} --version` stdout");
    let err_ctx = format!("{label}: `{shown} --version` stderr");
    let collected = tokio::time::timeout(timeout, async {
        tokio::join!(
            read_capped(out_pipe, VERSION_PROBE_OUTPUT_LIMIT, &out_ctx),
            read_capped(err_pipe, VERSION_PROBE_OUTPUT_LIMIT, &err_ctx),
            child.wait(),
        )
    })
    .await;
    let (stdout, stderr, waited) = match collected {
        Ok(collected) => collected,
        Err(_) => {
            crate::log_legacy!(
                "[AgentBinary] {label}: `{shown} --version` timed out after {timeout:?}"
            );
            return None;
        }
    };
    let status = match waited {
        Ok(status) => status,
        Err(e) => {
            crate::log_legacy!(
                "[AgentBinary] {label}: waiting for `{shown} --version` failed: {e}"
            );
            return None;
        }
    };
    if !status.success() {
        crate::log_legacy!(
            "[AgentBinary] {label}: `{shown} --version` exited {status}: {}",
            log_excerpt(&stderr, VERSION_PROBE_LOG_EXCERPT)
        );
        return None;
    }
    let parsed = parse_agent_version(&stdout);
    if parsed.is_none() {
        crate::log_legacy!(
            "[AgentBinary] {label}: `{shown} --version` printed no recognizable version: '{}'",
            log_excerpt(&stdout, VERSION_PROBE_LOG_EXCERPT)
        );
    }
    parsed
}

/// INVARIANT: KEEP at most `limit` bytes from one of a probe's pipes, as lossy UTF-8, then
/// drain the rest without keeping it.
///
/// Both halves matter. Keeping only `limit` is what bounds memory. Draining the
/// remainder stops that bound from costing correctness. A child whose pipe fills
/// blocks on the write and never exits. Merely stopping at the cap would turn a
/// legitimate CLI with a chatty banner into a timeout.
/// The drain is bounded in time by the caller's timeout and in memory by the
/// scratch buffer.
///
/// `context` names the agent, command and stream for the one thing worth
/// logging here. A read error is reported but not propagated: whatever arrived
/// before it is still worth parsing, and the caller already logs the output it
/// could not recognize, which is the actionable half.
async fn read_capped(
    pipe: Option<impl tokio::io::AsyncRead + Unpin>,
    limit: u64,
    context: &str,
) -> String {
    use tokio::io::AsyncReadExt as _;
    let Some(mut pipe) = pipe else {
        return String::new();
    };
    let mut kept = Vec::new();
    if let Err(e) = (&mut pipe).take(limit).read_to_end(&mut kept).await {
        crate::log_legacy!("[AgentBinary] {context} read failed: {e}");
        return String::from_utf8_lossy(&kept).into_owned();
    }
    let mut sink = [0u8; 4096];
    loop {
        match pipe.read(&mut sink).await {
            Ok(0) => break,
            Ok(_) => continue,
            Err(e) => {
                crate::log_legacy!("[AgentBinary] {context} drain failed: {e}");
                break;
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

fn log_excerpt(text: &str, max: usize) -> &str {
    let text = text.trim();
    &text[..text.floor_char_boundary(max)]
}

fn parse_agent_version(output: &str) -> Option<String> {
    output
        .lines()
        .next()?
        .split_whitespace()
        .find_map(version_token)
        .map(str::to_string)
}

fn version_token(word: &str) -> Option<&str> {
    let trimmed = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let core = trimmed.strip_prefix('v').unwrap_or(trimmed);
    (core.starts_with(|c: char| c.is_ascii_digit()) && core.contains('.')).then_some(core)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_shapes_both_shipped_agents_print() {
        assert_eq!(
            parse_agent_version("2.1.224 (Claude Code)\n").as_deref(),
            Some("2.1.224")
        );
        assert_eq!(
            parse_agent_version("codex-cli 0.147.0\n").as_deref(),
            Some("0.147.0")
        );
    }

    #[test]
    fn keeps_a_prerelease_suffix_and_strips_a_leading_v() {
        assert_eq!(
            parse_agent_version("v1.0.0-beta.3").as_deref(),
            Some("1.0.0-beta.3")
        );
        assert_eq!(
            parse_agent_version("mytool version 2.39.5").as_deref(),
            Some("2.39.5")
        );
    }

    #[test]
    fn reads_only_the_first_line() {
        assert_eq!(
            parse_agent_version("3.2.1 (Some CLI)\nloaded /home/u/.config/some.json\n").as_deref(),
            Some("3.2.1")
        );
    }

    #[test]
    fn returns_none_rather_than_guessing() {
        assert_eq!(parse_agent_version("no version here"), None);
        assert_eq!(parse_agent_version("build 20260808"), None);
        assert_eq!(parse_agent_version(""), None);
        assert_eq!(parse_agent_version("\n"), None);
    }

    fn status(source: &'static str, path: Option<&str>, valid: bool) -> AgentBinaryStatus {
        AgentBinaryStatus {
            path: path.map(str::to_string),
            source,
            valid,
            error: None,
            version: None,
        }
    }

    #[test]
    fn probes_only_a_resolved_valid_binary() {
        assert_eq!(
            version_probe_target(&status("detected", Some("/y/claude"), true)),
            Some("/y/claude")
        );
        assert_eq!(
            version_probe_target(&status("path", Some("/z/codex"), true)),
            Some("/z/codex")
        );
        assert_eq!(
            version_probe_target(&status("override", Some("/x/claude"), true)),
            Some("/x/claude")
        );
    }

    #[test]
    fn never_probes_an_invalid_override_or_a_missing_binary() {
        assert_eq!(
            version_probe_target(&status("override", Some("/typo/claude"), false)),
            None,
            "a path that isn't an executable file must never be executed"
        );
        assert_eq!(
            version_probe_target(&status("not-found", None, false)),
            None
        );
    }

    fn fake_binary(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        crate::runtime::stub_executable::write_stub_executable(
            &path,
            &format!("#!/bin/sh\n{body}\n"),
        );
        path
    }

    const UNREACHABLE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_reports_the_version_a_healthy_binary_prints() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bin = fake_binary(tmp.path(), "agent", "echo '4.5.6 (Fake Agent)'");
        assert_eq!(
            probe_agent_version(CodingAgent::Codex, &bin, UNREACHABLE_DEADLINE)
                .await
                .as_deref(),
            Some("4.5.6")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_degrades_to_none_on_a_failing_or_silent_binary() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let exits_nonzero = fake_binary(tmp.path(), "broken", "echo boom >&2; exit 1");
        let says_nothing_useful = fake_binary(tmp.path(), "quiet", "echo 'usage: quiet [opts]'");
        let missing = tmp.path().join("does-not-exist");
        let timeout = UNREACHABLE_DEADLINE;
        for bin in [&exits_nonzero, &says_nothing_useful, &missing] {
            assert_eq!(
                probe_agent_version(CodingAgent::ClaudeCode, bin, timeout).await,
                None,
                "a misbehaving binary must yield no version, never an error or a placeholder"
            );
        }
    }

    #[tokio::test]
    async fn read_capped_keeps_only_the_cap_and_drains_the_rest() {
        let payload = vec![b'x'; 64 * 1024];
        let kept = read_capped(Some(payload.as_slice()), 16, "test").await;
        assert_eq!(
            kept.len(),
            16,
            "output past the cap must be dropped, not buffered"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_keeps_the_version_of_a_binary_that_floods_afterwards() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bin = fake_binary(
            tmp.path(),
            "chatty",
            "echo '5.6.7 (Chatty)'\nhead -c 262144 /dev/zero | tr '\\0' 'x'",
        );
        assert_eq!(
            probe_agent_version(CodingAgent::Codex, &bin, UNREACHABLE_DEADLINE)
                .await
                .as_deref(),
            Some("5.6.7"),
            "far more output than the cap must not lose the answer or stall the probe"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_gives_up_at_the_timeout() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bin = fake_binary(tmp.path(), "wedged", "sleep 30");
        let started = tokio::time::Instant::now();
        let version = probe_agent_version(
            CodingAgent::Codex,
            &bin,
            std::time::Duration::from_millis(200),
        )
        .await;
        assert_eq!(version, None);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the probe must return at its deadline, not wait out the child"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn enrichment_adds_the_version_and_leaves_the_resolution_alone() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bin = fake_binary(tmp.path(), "claude", "echo '7.8.9 (Claude Code)'");
        let configured = bin.to_string_lossy().into_owned();

        let sync = detect_agent_binary(CodingAgent::ClaudeCode, Some(&configured));
        let enriched = detect_agent_binary_within(
            CodingAgent::ClaudeCode,
            Some(&configured),
            std::time::Duration::from_secs(120),
        )
        .await;

        assert_eq!(enriched.path, sync.path);
        assert_eq!(enriched.source, sync.source);
        assert_eq!(enriched.valid, sync.valid);
        assert_eq!(enriched.error, sync.error);
        assert_eq!(sync.version, None, "the sync resolution executes nothing");
        assert_eq!(enriched.version.as_deref(), Some("7.8.9"));
    }

    #[tokio::test]
    async fn enrichment_keeps_an_invalid_overrides_error_and_adds_no_version() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let typo = tmp.path().join("claude").to_string_lossy().into_owned();
        let status = detect_agent_binary_with_version(CodingAgent::ClaudeCode, Some(&typo)).await;
        assert_eq!(status.source, "override");
        assert!(!status.valid);
        assert!(
            status
                .error
                .as_deref()
                .is_some_and(|e| e.contains(crate::core::prefs::CODING_AGENT_CLAUDE_PATH.key())),
            "the spawn-failure message naming the preference must survive"
        );
        assert_eq!(status.version, None);
    }
}
