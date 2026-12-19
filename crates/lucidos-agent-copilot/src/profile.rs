//! Subprocess profile, CLI arguments, sandbox wrapping, and environment lockdown
//! for one Copilot coding-agent spawn (ADR 0645, ADR 0881).

#[cfg(test)]
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use copilot_sdk::rpc::SandboxConfig;
use copilot_sdk::SessionId;
use uuid::Uuid;

use crate::auth::normalized_enterprise_host;
use crate::managed::PROFILES_DIR;
use crate::runtime::agent_sandbox::{Sandbox, SandboxedCommand};
use crate::runtime::lucidos_cli::lucidos_cli_dir;
use crate::runtime::spawn_env::{apply_lucidos_env, apply_review_temp_env, command_secret_values};
use crate::runtime::SpawnArgs;
use lucidos_core::paths::COPILOT_SESSIONS_SUBPATH;

/// INVARIANT: Copilot runs exclusively in headless stdio JSON-RPC server mode
/// with auto-update and ambient login disabled (ADR 0881).
pub const LOCKDOWN_ARGS: [&str; 4] = ["--server", "--stdio", "--no-auto-update", "--no-auto-login"];

/// Environment variables that could leak an ambient auth token or bypass
/// Lucidos's stdio `GitHubTokenProvider` boundary (ADR 0509, ADR 0645, ADR 0881).
pub const STRIPPED_AUTH_ENV_VARS: [&str; 14] = [
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "COPILOT_GITHUB_TOKEN",
    "COPILOT_TOKEN",
    "COPILOT_SDK_AUTH_TOKEN",
    "COPILOT_API_TOKEN",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "OPENROUTER_API_KEY",
    "XAI_API_KEY",
    "GH_HOST",
];

/// Filesystem directories owned by one Copilot session.
pub struct CopilotProfile {
    /// Read-only per-thread profile directory under `~/.lucidos/copilot/profiles/<id>`,
    /// hidden from sibling sessions by the OS sandbox.
    pub profile_dir: PathBuf,
    /// Writable Copilot runtime state directory (`COPILOT_HOME` and `configDirectory`),
    /// under `<workspace>/.lucidos/copilot-sessions/<thread_id>` (or review tempdir).
    pub state_dir: PathBuf,
}

impl CopilotProfile {
    pub fn prepare(
        managed_root: &Path,
        workspace: &Path,
        thread_id: Uuid,
        copy: Option<Uuid>,
        state_dir_override: Option<&Path>,
    ) -> io::Result<Self> {
        let thread = thread_id.to_string();
        let profile_dir = managed_root.join(PROFILES_DIR).join(match copy {
            Some(copy_id) => format!("{thread}.{copy_id}"),
            None => thread.clone(),
        });
        create_private_dir(&profile_dir)?;

        let state_dir = match state_dir_override {
            Some(override_dir) => {
                let dir = override_dir.canonicalize()?;
                create_private_dir(&dir)?;
                dir
            }
            None => {
                let sessions_root = workspace.join(COPILOT_SESSIONS_SUBPATH);
                create_private_dir(&sessions_root)?;
                let dir = sessions_root.join(&thread);
                create_private_dir(&dir)?;
                dir
            }
        };

        Ok(Self {
            profile_dir,
            state_dir,
        })
    }

    /// Best-effort cleanup of a temporary side-question profile folder.
    pub fn remove_profile_dir(&self) {
        let _ = std::fs::remove_dir_all(&self.profile_dir);
    }
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Deterministic Copilot session identifier for a Lucidos thread so restarts
/// resume the same transcript via `resumeSession`.
pub fn deterministic_session_id(thread_id: Uuid) -> SessionId {
    SessionId::new(format!("lucidos-copilot-{thread_id}"))
}

/// Disable Copilot's built-in sandbox because Seatbelt/bubblewrap cannot nest
/// inside Lucidos's OS sandbox (ADR 0645, ADR 0881).
pub fn disabled_copilot_sandbox() -> SandboxConfig {
    let mut cfg = SandboxConfig::default();
    cfg.enabled = false;
    cfg
}

/// Build the OS-sandboxed `copilot --server --stdio --no-auto-update --no-auto-login`
/// command and collect secret strings to scrub from stderr tails.
pub fn build_spawn_command(
    binary: &Path,
    profile: &CopilotProfile,
    args: &SpawnArgs<'_>,
    sandbox: &Sandbox,
    review_temp_dir: Option<&Path>,
    enterprise_domain: Option<&str>,
    oauth_token_for_redaction: &str,
) -> Result<(SandboxedCommand, Vec<String>), Box<dyn std::error::Error + Send + Sync>> {
    let cli_dir = lucidos_cli_dir();
    let mut cmd = sandbox
        .opening_read_only(&profile.profile_dir)
        .command(binary)?;

    cmd.args(LOCKDOWN_ARGS)
        .current_dir(args.worktree_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    apply_lucidos_env(&mut cmd, args, cli_dir, sandbox.compile_cache(), "Copilot");
    if let Some(review_root) = review_temp_dir {
        let review_root = apply_review_temp_env(&mut cmd, review_root)?;
        // On macOS, Copilot's SEA loader ignores XDG_CACHE_HOME and extracts
        // into `~/Library/Caches/copilot/pkg/...`. `StrictReview` denies that
        // path with EPERM whenever a new version has not been extracted yet.
        // Point both cache overrides inside the review tempdir so neither
        // `~/Library/Caches` nor a user-set `COPILOT_PKG_CACHE_HOME` escapes.
        let copilot_cache = review_root.join("cache").join("copilot");
        cmd.env("COPILOT_CACHE_HOME", &copilot_cache)
            .env("COPILOT_PKG_CACHE_HOME", &copilot_cache);
    }

    // INVARIANT: Strip all ambient auth tokens AFTER apply_lucidos_env so even
    // user-configured env vars cannot bypass stdio token delivery.
    for name in STRIPPED_AUTH_ENV_VARS {
        cmd.env_remove(name);
    }

    cmd.env("COPILOT_HOME", &profile.state_dir)
        .env("COPILOT_AUTO_UPDATE", "false")
        .env("COPILOT_DISABLE_KEYTAR", "1")
        .env("COPILOT_TELEMETRY_DISABLED", "true");

    if let Some(host) = normalized_enterprise_host(enterprise_domain) {
        cmd.env("GH_HOST", host);
    }

    let mut secrets = command_secret_values(&cmd);
    if !oauth_token_for_redaction.is_empty() {
        secrets.push(oauth_token_for_redaction.to_string());
    }

    Ok((cmd, secrets))
}

/// Collect the effective env map of a `SandboxedCommand` for tests.
#[cfg(test)]
pub(crate) fn command_env_snapshot(cmd: &SandboxedCommand) -> Vec<(OsString, Option<OsString>)> {
    cmd.as_std()
        .get_envs()
        .map(|(k, v)| (k.to_owned(), v.map(ToOwned::to_owned)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::thread_events::CodingAgentKind;
    use crate::runtime::agent_run_marker::AgentRun;

    #[test]
    fn deterministic_session_id_is_stable_per_thread() {
        let id = Uuid::new_v4();
        let a = deterministic_session_id(id);
        let b = deterministic_session_id(id);
        assert_eq!(a, b);
        assert!(a.as_str().contains(&id.to_string()));
    }

    #[test]
    fn disabled_sandbox_sets_enabled_false() {
        assert!(!disabled_copilot_sandbox().enabled);
    }

    #[test]
    fn spawn_command_strips_tokens_sets_lockdown_env_and_never_leaks_oauth_token() {
        let tmp = tempfile::tempdir().unwrap();
        let managed_root = tmp.path().join("managed");
        let workspace = tmp.path().join("ws");
        let worktree = tmp.path().join("wt");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();

        let thread_id = Uuid::new_v4();
        let profile =
            CopilotProfile::prepare(&managed_root, &workspace, thread_id, None, None).unwrap();
        let fake_token = "gho_never_leak_into_env_or_argv_12345";
        let user_env = vec![
            ("GITHUB_TOKEN".to_string(), "ghp_ambient_leak".to_string()),
            ("COPILOT_TOKEN".to_string(), "gho_ambient_leak".to_string()),
            ("MY_SAFE_VAR".to_string(), "hello".to_string()),
        ];

        let args = SpawnArgs {
            restore_generation: None,
            worktree_path: &worktree,
            coding_agent_kind: CodingAgentKind::Lucidos,
            workspace_path: &workspace,
            allowed_tools: None,
            system_prompt: None,
            session_context: None,
            resume_session_id: None,
            model: Some("fusion"),
            reasoning_effort: Some("high"),
            thread_id,
            spawning_event_id: None,
            repo_name: Some("Lucidos"),
            interactive: true,
            user_env_vars: &user_env,
            build_slot_class: lucidos_build_slot::SlotClass::Ordinary,
            account_pin: None,
            binary_override: None,
            permission_mode: None,
            additional_directories: &[],
            auto_compact: None,
            keep_alive: false,
            agent_run: AgentRun::unrecorded(),
            sandbox: Sandbox::unsandboxed(),
            read_only_review: false,
            approved_billing_provider: None,
        };

        let (cmd, secrets) = build_spawn_command(
            Path::new("/usr/local/bin/copilot"),
            &profile,
            &args,
            &args.sandbox,
            None,
            Some("company.ghe.com"),
            fake_token,
        )
        .unwrap();

        let argv: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv, LOCKDOWN_ARGS);
        assert!(argv.iter().all(|a| !a.contains(fake_token)));

        let envs = command_env_snapshot(&cmd);
        let env_val = |name: &str| {
            envs.iter()
                .find(|(k, _)| k == name)
                .and_then(|(_, v)| v.as_ref())
                .map(|v| v.to_string_lossy().into_owned())
        };
        assert_eq!(env_val("COPILOT_AUTO_UPDATE").as_deref(), Some("false"));
        assert_eq!(env_val("COPILOT_DISABLE_KEYTAR").as_deref(), Some("1"));
        assert_eq!(
            env_val("COPILOT_TELEMETRY_DISABLED").as_deref(),
            Some("true")
        );
        assert_eq!(
            env_val("COPILOT_HOME").as_deref(),
            Some(profile.state_dir.to_string_lossy().as_ref())
        );
        assert_eq!(env_val("GH_HOST").as_deref(), Some("company.ghe.com"));
        assert_eq!(env_val("GITHUB_TOKEN"), None);
        assert_eq!(env_val("GH_TOKEN"), None);
        assert_eq!(env_val("COPILOT_TOKEN"), None);
        assert_eq!(env_val("COPILOT_GITHUB_TOKEN"), None);
        assert_eq!(env_val("COPILOT_SDK_AUTH_TOKEN"), None);
        assert_eq!(env_val("MY_SAFE_VAR").as_deref(), Some("hello"));

        // Verify the OAuth token appears nowhere in any env var value,
        // while still being registered in `secrets` for stderr scrubbing.
        for (_, v) in &envs {
            if let Some(val) = v {
                assert!(
                    !val.to_string_lossy().contains(fake_token),
                    "OAuth token leaked into child env!"
                );
            }
        }
        assert!(secrets.iter().any(|s| s == fake_token));
    }

    #[test]
    fn review_spawn_redirects_copilot_cache_inside_review_tempdir() {
        let tmp = tempfile::tempdir().unwrap();
        let managed_root = tmp.path().join("managed");
        let workspace = tmp.path().join("ws");
        let worktree = tmp.path().join("wt");
        let review_dir = tmp.path().join("review");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&review_dir).unwrap();

        let thread_id = Uuid::new_v4();
        let profile = CopilotProfile::prepare(
            &managed_root,
            &workspace,
            thread_id,
            None,
            Some(&review_dir),
        )
        .unwrap();
        let user_env = vec![
            (
                "COPILOT_CACHE_HOME".to_string(),
                "/outside/copilot-cache".to_string(),
            ),
            (
                "COPILOT_PKG_CACHE_HOME".to_string(),
                "/outside/copilot-pkg-cache".to_string(),
            ),
        ];

        let args = SpawnArgs {
            restore_generation: None,
            worktree_path: &worktree,
            coding_agent_kind: CodingAgentKind::Lucidos,
            workspace_path: &workspace,
            allowed_tools: None,
            system_prompt: None,
            session_context: None,
            resume_session_id: None,
            model: Some("fusion"),
            reasoning_effort: Some("high"),
            thread_id,
            spawning_event_id: None,
            repo_name: Some("Lucidos"),
            interactive: false,
            user_env_vars: &user_env,
            build_slot_class: lucidos_build_slot::SlotClass::Ordinary,
            account_pin: None,
            binary_override: None,
            permission_mode: None,
            additional_directories: &[],
            auto_compact: None,
            keep_alive: false,
            agent_run: AgentRun::unrecorded(),
            sandbox: Sandbox::unsandboxed(),
            read_only_review: true,
            approved_billing_provider: None,
        };

        let (cmd, _) = build_spawn_command(
            Path::new("/usr/local/bin/copilot"),
            &profile,
            &args,
            &args.sandbox,
            Some(&review_dir),
            None,
            "",
        )
        .unwrap();

        let envs = command_env_snapshot(&cmd);
        let env_val = |name: &str| {
            envs.iter()
                .find(|(k, _)| k == name)
                .and_then(|(_, v)| v.as_ref())
                .map(PathBuf::from)
        };
        let expected_cache = review_dir
            .canonicalize()
            .unwrap()
            .join("cache")
            .join("copilot");
        assert_eq!(env_val("COPILOT_CACHE_HOME"), Some(expected_cache.clone()));
        assert_eq!(env_val("COPILOT_PKG_CACHE_HOME"), Some(expected_cache));
    }
}
