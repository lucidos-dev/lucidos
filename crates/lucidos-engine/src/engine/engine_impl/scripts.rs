use super::super::*;
use crate::core::script_output::ScriptSuccess;
use crate::core::subprocess_origin::subprocess_origin_env_vars;

/// A script trigger run that exited 0. `refused_folder` names a folder outside
/// the trigger's grants where the sandbox refused a write the script survived.
#[derive(Debug)]
pub struct ScriptRun {
    pub output: String,
    pub refused_folder: Option<crate::triggers::folder_grant::TriggerFolderGrant>,
}

const SHELL_SCRIPT_TIMEOUT_SECS: u64 = crate::llm::tools::MAX_TIMEOUT_SECS;

impl LucidosEngine {
    pub async fn record_trigger_completed(
        &self,
        trigger_id: &str,
        trigger_name: &str,
        result_summary: &str,
        thread_id: Option<Uuid>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let result_summary =
            crate::triggers::ensure_non_empty_summary(result_summary, trigger_name);
        if let Some(tid) = thread_id {
            self.event_bus
                .emit(event_bus::BusEvent::Thread {
                    thread_id: tid,
                    event: thread_events::ThreadEvent::TriggerCompleted {
                        trigger_id: trigger_id.to_string(),
                        trigger_name: Some(trigger_name.to_string()),
                        result_summary: Some(result_summary),
                    },
                    meta: thread_events::EventMeta {
                        channel: Some(crate::engine::thread_events::EventChannel::Trigger),
                        ..thread_events::EventMeta::NONE
                    },
                })
                .await?;
        } else {
            self.event_bus
                .emit(crate::engine::event_bus::BusEvent::System(
                    crate::engine::event_bus::SystemEvent::TriggerCompleted {
                        trigger_id: trigger_id.to_string(),
                        trigger_name: trigger_name.to_string(),
                        result_summary,
                    },
                ))
                .await?;
        }
        Ok(())
    }

    pub async fn get_conversation_at_event(
        &self,
        event_id: Uuid,
    ) -> Result<ConversationSnapshot, Box<dyn std::error::Error + Send + Sync>> {
        let workspace_path = self.workspace_path.clone();
        self.event_store
            .get_conversation_at_event(event_id, move |commit| {
                let artifact_manager = crate::core::ArtifactManager::new(workspace_path)?;
                if let Some(commit) = commit {
                    Ok(artifact_manager.list_artifacts_at_commit(commit)?)
                } else {
                    Ok(artifact_manager.list_artifacts()?)
                }
            })
            .await
    }

    /// INVARIANT: General subprocess environment. Stored credentials and OAuth tokens
    /// stay engine-only; HTTP and mailbox operations use broker routes (ADR 0698).
    pub(crate) async fn build_script_env_vars(
        &self,
        thread_id: Option<Uuid>,
        emitting_trigger_id: Option<&str>,
    ) -> ScriptEnv {
        ScriptEnv {
            vars: self
                .build_env_without_secrets(subprocess_origin_env_vars(
                    thread_id,
                    crate::scheduler::user_tasks::current_event_trigger_depth(),
                    emitting_trigger_id,
                ))
                .await,
        }
    }

    /// INVARIANT: Env for a coding agent's *background task*: what the agent's own shell
    /// gets (`runtime::spawn_env::apply_lucidos_env`), and no more.
    ///
    /// **No `CRED_*` or `OAUTH_*`.** A coding agent's shell never holds the
    /// workspace's secrets. A task it starts through the engine must not
    /// either, or the route would hand them over. The compile env follows the
    /// agent's rule, so a build that works in its shell works here too.
    pub async fn build_agent_task_env_vars(
        &self,
        thread_id: Uuid,
        worktree: &std::path::Path,
        sandbox: crate::runtime::spawn_env::AgentSandbox,
    ) -> Result<Vec<(String, String)>, String> {
        let depth =
            crate::scheduler::user_tasks::chain_depth_for_thread(thread_id).unwrap_or_default();
        let mut env_vars = self
            .build_env_without_secrets(subprocess_origin_env_vars(Some(thread_id), depth, None))
            .await;
        env_vars.extend(
            crate::runtime::spawn_env::agent_compile_env(sandbox, worktree)
                .into_iter()
                .map(|(key, value)| (key.to_string(), value)),
        );
        let class = crate::engine::main_check::repair_build_class(&self.pool, thread_id)
            .await
            .map_err(|error| format!("Could not read repair build class: {error}"))?;
        env_vars.push((
            lucidos_build_slot::ENV_CLASS.to_string(),
            class.as_str().to_string(),
        ));
        Ok(env_vars)
    }

    pub async fn build_event_hook_env_vars(
        &self,
        chain_depth: u32,
        slug: &str,
    ) -> Vec<(String, String)> {
        self.build_env_without_secrets(crate::core::subprocess_origin::event_hook_origin_env_vars(
            chain_depth,
            slug,
        ))
        .await
    }

    pub async fn build_event_hook_choices_env_vars(&self) -> Vec<(String, String)> {
        self.build_env_without_secrets(Vec::new()).await
    }

    async fn build_env_without_secrets(
        &self,
        origin: Vec<(&'static str, String)>,
    ) -> Vec<(String, String)> {
        use crate::core::EnvironmentVariableStore;

        // INVARIANT: User-managed environment variables FIRST. The spawn applies the pairs
        // in order, so an engine-owned var always wins a collision. `env_pairs`
        // also drops reserved names, as a second backstop.
        let mut env_vars = EnvironmentVariableStore::spawn_pairs(&self.pool, "Python").await;
        let ps_shim_dir = crate::runtime::agent_sandbox::ps_shim_dir_for_workspace(
            &self.pool,
            self.workspace_path(),
            crate::runtime::lucidos_cli::lucidos_cli_dir(),
        )
        .await;
        env_vars.extend(engine_owned_script_env(
            self.workspace_path(),
            ps_shim_dir.as_deref(),
            origin,
        ));
        env_vars
    }

    /// INVARIANT: Raw credential lookups fail with broker guidance and never raise a grant card.
    pub async fn check_tool_raw_credential_use(&self, command: &str) -> Result<(), String> {
        let mentions =
            crate::core::credentials::SecretMentions::of_command(command, self.workspace_path());
        if let Some(note) =
            crate::core::raw_credential_grants::raw_lookup_note(self.pool(), &mentions)
                .await
                .map_err(|e| format!("Could not check raw credential uses: {e}"))?
        {
            return Err(note);
        }
        Ok(())
    }

    pub async fn build_tool_env_vars(
        &self,
        thread_id: Uuid,
        command: &str,
    ) -> Result<ScriptEnv, String> {
        self.check_tool_raw_credential_use(command).await?;
        let trigger = crate::scheduler::user_tasks::current_trigger_id();
        Ok(self
            .build_script_env_vars(Some(thread_id), trigger.as_deref())
            .await)
    }

    pub async fn capture_bash_tool_environment(
        &self,
        thread_id: Uuid,
    ) -> crate::core::shell::BashToolEnvironment {
        let trigger = crate::scheduler::user_tasks::current_trigger_id();
        let env = self
            .build_script_env_vars(Some(thread_id), trigger.as_deref())
            .await;
        crate::core::shell::BashToolEnvironment::capture(env.vars)
    }

    pub fn trigger_execution_sandbox(
        &self,
        sandbox: &crate::runtime::agent_sandbox::Sandbox,
        trigger_id: &str,
    ) -> crate::runtime::agent_sandbox::Sandbox {
        let workspace = self.workspace_path();
        use crate::scheduler::user_tasks::TRIGGER_DEFINITION;

        let grants = TRIGGER_DEFINITION
            .try_with(|digest| {
                self.trigger_configs
                    .read()
                    .unwrap()
                    .get(trigger_id)
                    .filter(|config| config.definition_digest() == *digest)
                    .map(|config| config.folder_grants.clone())
            })
            .ok()
            .flatten()
            .unwrap_or_default();
        let folders: Vec<_> = grants
            .into_iter()
            .chain(crate::scheduler::user_tasks::run_folder_grants())
            .filter(|grant| grant.still_valid(workspace))
            .map(|grant| grant.folder)
            .collect();
        sandbox.for_trigger(workspace, &folders)
    }

    pub async fn execute_script(
        &self,
        script_path: &str,
        args: &[String],
        extra_env: &[(String, String)],
        emitting_trigger_id: Option<&str>,
    ) -> Result<ScriptRun, Box<dyn std::error::Error + Send + Sync>> {
        if crate::core::is_path_traversal(script_path) {
            return Err("Invalid script path: must be relative, no '..'".into());
        }

        let full_path = self.workspace_path.join(script_path);
        if !full_path.exists() {
            return Err(format!("Script not found: {}", script_path).into());
        }

        let extension = std::path::Path::new(script_path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");

        let mut env_vars = vec![
            ("LUCIDOS_SCRIPT_PATH".to_string(), script_path.to_string()),
            (
                "LUCIDOS_ARGS".to_string(),
                serde_json::to_string(args).unwrap_or_default(),
            ),
        ];
        for (i, arg) in args.iter().enumerate() {
            env_vars.push((format!("LUCIDOS_ARG_{}", i), arg.clone()));
        }
        let mentions = crate::core::credentials::SecretMentions::of_script_file(&full_path);
        if let Some(note) =
            crate::core::raw_credential_grants::raw_lookup_note(self.pool(), &mentions).await?
        {
            return Err(note.into());
        }
        let script_env = self.build_script_env_vars(None, emitting_trigger_id).await;
        env_vars.extend(script_env.vars.iter().cloned());
        env_vars.extend(extra_env.iter().cloned());

        let mut secrets =
            crate::core::subprocess_secret_values(&env_vars, crate::core::inherited_secret_env());
        match crate::core::credentials::stored_secret_values(self.pool()).await {
            Ok(stored) => secrets.extend(stored),
            Err(e) => {
                crate::log_legacy!(
                    "[Script] Could not read stored secrets to mask script output: {e}"
                )
            }
        }

        let sandbox =
            crate::runtime::agent_sandbox::Sandbox::resolve(self.pool(), self.workspace_path())
                .await?;
        let sandbox = match emitting_trigger_id {
            Some(id) => self.trigger_execution_sandbox(&sandbox, id),
            None => sandbox,
        };
        let result = match extension {
            // INVARIANT: A script runs IN PLACE, from its real on-disk path — never from
            // a copy. `__file__`-relative resolution is the whole
            // point: a trigger script reaching its sibling `../state/` dir the
            // ordinary way must land in the real `data/triggers/<slug>/state/`.
            // Executing a copy under `.lucidos/exhaust/<uuid>/` silently
            // redirects every such path into a phantom dir that no human writes
            // to, and nothing errors (the 2026-07-29 notary-verdict-watch
            // incident). Mirrors the `.sh` branch, which has always run the real
            // path. The copy mechanism stays for `run_python` — there the LLM
            // supplies code as a string with no home on disk.
            "py" => self
                .python_runtime
                .execute_file_with_env(&sandbox, &full_path, env_vars)
                .await
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() }),
            "sh" => {
                execute_shell_script(
                    &sandbox,
                    &full_path,
                    self.workspace_path(),
                    env_vars,
                    std::time::Duration::from_secs(SHELL_SCRIPT_TIMEOUT_SECS),
                )
                .await
            }
            _ => {
                let msg = match crate::triggers::validate_script_extension(script_path) {
                    Err(e) => e,
                    Ok(()) => format!("No runtime configured for '.{}' scripts", extension),
                };
                return Err(msg.into());
            }
        };

        match crate::core::credentials::stored_secret_values(self.pool()).await {
            Ok(stored) => secrets.extend(stored),
            Err(e) => {
                crate::log_legacy!(
                    "[Script] Could not read stored secrets to mask script output: {e}"
                )
            }
        }

        let run = match result {
            Ok(run) => run,
            Err(e) => {
                let diagnostic = crate::core::redact_subprocess_output(&e.to_string(), &secrets);
                return Err(crate::triggers::folder_grant::script_failure(
                    &sandbox,
                    self.workspace_path(),
                    diagnostic,
                ));
            }
        };

        self.commit_dirty_logged("Script task output", script_path)
            .await;

        let refused_folder = run.refusal_evidence.and_then(|evidence| {
            let evidence = crate::core::redact_subprocess_output(&evidence, &secrets);
            crate::triggers::folder_grant::folder_refusal(
                &sandbox,
                self.workspace_path(),
                &evidence,
            )
        });
        Ok(ScriptRun {
            output: crate::core::redact_subprocess_output(&run.stdout, &secrets),
            refused_folder,
        })
    }

    pub async fn commit_dirty_logged(&self, message: &str, context: &str) {
        // INVARIANT: The timeout covers preparation and waiting for the repo lock.
        // Once the final rescan and commit start, the blocking task keeps the lock
        // until it finishes. A later auto-commit can pick up any remaining files.
        match tokio::time::timeout(
            std::time::Duration::from_secs(30),
            self.artifact_manager.commit_all_dirty(message),
        )
        .await
        {
            Ok(Ok(Some(commit))) => {
                log_legacy!(
                    "[Engine] Auto-committed dirty data files after {} ({})",
                    context,
                    &commit[..commit.floor_char_boundary(7)]
                );
            }
            Ok(Err(e)) => {
                log_legacy!(
                    "[Engine] Failed to commit dirty data files after {}: {}",
                    context,
                    e
                );
            }
            Err(_) => {
                log_legacy!(
                    "[Engine] commit_all_dirty timed out (30s) after {}",
                    context
                );
            }
            Ok(Ok(None)) => {}
        }
    }
}

#[derive(Debug, Default)]
pub struct ScriptEnv {
    pub vars: Vec<(String, String)>,
}

pub async fn stored_secret_values(pool: &sqlx::PgPool) -> Result<Vec<String>, String> {
    use crate::core::credentials::credential_env_vars_for;
    use crate::core::{oauth, CredentialStore, EnvironmentVariableStore, OAuthStore};

    let mut pairs = EnvironmentVariableStore::env_pairs(pool)
        .await
        .map_err(|e| format!("failed to load environment variables: {e}"))?;
    let creds = CredentialStore::list_all_with_secrets(pool)
        .await
        .map_err(|e| format!("failed to load credentials: {e}"))?;
    let resolver = crate::core::secret_reference::engine_resolver(pool);
    for cred in creds
        .into_iter()
        .filter(|cred| cred.auth_type.is_injectable() && !cred.holds_reference())
    {
        pairs.extend(credential_env_vars_for(cred, &resolver).await?);
    }
    let accounts = OAuthStore::list_all_with_tokens(pool)
        .await
        .map_err(|e| format!("failed to load OAuth accounts: {e}"))?;
    pairs.extend(oauth::account_env_vars(accounts));
    Ok(crate::core::subprocess_secret_values(
        &pairs,
        crate::core::inherited_secret_env(),
    ))
}

/// INVARIANT: Masks every stored event payload against [`stored_secret_values`].
///
/// Each reader that hands stored rows out, to the model or over HTTP, calls
/// this. An `Err` means the rows are not masked, so the caller must withhold
/// them.
pub async fn mask_stored_events(
    pool: &sqlx::PgPool,
    events: &mut [crate::core::EventRow],
) -> Result<(), String> {
    if events.is_empty() {
        return Ok(());
    }
    let secrets = stored_secret_values(pool).await?;
    for event in events {
        crate::core::redact_subprocess_output_in_json(&mut event.payload, &secrets);
    }
    Ok(())
}

fn engine_owned_script_env(
    workspace: &std::path::Path,
    ps_shim_dir: Option<&std::path::Path>,
    origin: Vec<(&'static str, String)>,
) -> Vec<(String, String)> {
    use crate::runtime::lucidos_cli::{lucidos_cli_dir, workspace_script_env_vars};

    let pg_bin_dir = std::env::var_os("LUCIDOS_PG_BIN_DIR").map(std::path::PathBuf::from);
    let mut env_vars = workspace_script_env_vars(
        workspace,
        lucidos_cli_dir(),
        ps_shim_dir,
        pg_bin_dir.as_deref(),
    );

    env_vars.extend(crate::core::lucidos_database_url_env());

    env_vars.extend(origin.into_iter().map(|(k, v)| (k.to_string(), v)));

    env_vars.extend(
        crate::core::subprocess_origin::host_protection_env_vars()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v)),
    );
    env_vars
}

/// Run a trigger's shell script and shape its result. A script that exits 0
/// under a trigger write scope also returns what it left about refused writes.
pub(crate) async fn execute_shell_script(
    sandbox: &crate::runtime::agent_sandbox::Sandbox,
    script_path: &std::path::Path,
    workspace_dir: &std::path::Path,
    env_vars: Vec<(String, String)>,
    timeout: std::time::Duration,
) -> Result<ScriptSuccess, Box<dyn std::error::Error + Send + Sync>> {
    use crate::core::sanitize_for_jsonb;

    let (output, outcome, pid, started) = run_shell_script_with_timeout(
        sandbox,
        script_path,
        workspace_dir,
        &env_vars,
        crate::core::inherited_secret_env(),
        timeout,
    )
    .await?;

    let stdout = sanitize_for_jsonb(&String::from_utf8_lossy(&output.stdout));
    let stderr = sanitize_for_jsonb(&String::from_utf8_lossy(&output.stderr));

    if outcome.is_success() {
        let refusal_evidence = sandbox
            .refusal_evidence(pid, started, format!("{stdout}\n{stderr}"))
            .await;
        Ok(ScriptSuccess {
            stdout,
            refusal_evidence,
        })
    } else {
        let error =
            crate::core::script_output::script_error_output(&stderr, &stdout, stdout.len() as u64);
        let denial = sandbox
            .seatbelt_write_refusal(pid, started)
            .await
            .map(|d| format!("\n{d}"))
            .unwrap_or_default();
        Err(format!(
            "Shell script error ({}):\n{error}{denial}",
            outcome.describe()
        )
        .into())
    }
}

/// INVARIANT: Run with `pipefail` in the workspace and strip inherited secrets.
/// Timeout or cancellation kills the script's process group.
/// The child's PID and start time identify Seatbelt write denials in the log.
async fn run_shell_script_with_timeout(
    sandbox: &crate::runtime::agent_sandbox::Sandbox,
    script_path: &std::path::Path,
    workspace_dir: &std::path::Path,
    env_vars: &[(String, String)],
    inherited: &crate::core::InheritedSecretEnv,
    timeout: std::time::Duration,
) -> Result<
    (
        std::process::Output,
        crate::core::shell::TaskOutcome,
        Option<u32>,
        chrono::DateTime<chrono::Utc>,
    ),
    Box<dyn std::error::Error + Send + Sync>,
> {
    let mut cmd = crate::core::shell::command_shell().script(sandbox, script_path)?;
    cmd.current_dir(workspace_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    crate::core::apply_to_subprocess_env(
        &mut cmd,
        env_vars,
        crate::core::InheritedSecrets::Strip(inherited),
    );

    let started = chrono::Utc::now();
    let child = crate::runtime::spawn_env::spawn_below_engine(&mut cmd)
        .map_err(|e| format!("Failed to spawn shell script: {}", e))?;

    let pid = child.id();
    let run = crate::runtime::spawn_env::wait_with_group_output(child, None);
    match tokio::time::timeout(timeout, run).await {
        Ok(Ok(output)) => {
            let outcome = crate::core::shell::TaskOutcome::from_status(output.status);
            Ok((output, outcome, pid, started))
        }
        Ok(Err(e)) => Err(format!("Error executing shell script: {}", e).into()),
        Err(_) => Err(format!("Shell script timed out after {}s", timeout.as_secs()).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_env_gets_the_read_only_handle_and_no_libpq_defaults() {
        crate::test_support::install_agent_database_url();
        let workspace = tempfile::TempDir::new().expect("tempdir");
        let env = engine_owned_script_env(
            workspace.path(),
            None,
            subprocess_origin_env_vars(Some(Uuid::new_v4()), 0, None),
        );
        for name in [
            "PGUSER",
            "PGPASSWORD",
            "PGHOST",
            "PGPORT",
            "PGDATABASE",
            "DATABASE_URL",
        ] {
            assert!(
                !env.iter().any(|(key, _)| key == name),
                "{name} reached a script"
            );
        }
        let handle = env
            .iter()
            .find(|(key, _)| key == crate::core::LUCIDOS_DATABASE_URL)
            .map(|(_, value)| value.as_str())
            .expect("a script gets the database handle");
        assert!(
            handle.ends_with(lucidos_pg_url::READ_ONLY_OPTION),
            "{handle}"
        );
    }

    #[tokio::test]
    async fn general_commands_never_receive_stored_secrets() {
        use crate::core::AuthType;
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
        crate::test_support::seed_credential(
            &pool,
            "example",
            "https://api.example.com",
            AuthType::Bearer,
            "credential-canary",
        )
        .await;
        crate::core::OAuthStore::connect(
            &pool,
            &engine.event_bus,
            "google",
            Some("user@example.com"),
            None,
            "oauth-canary",
            None,
            None,
            "",
            "",
            None,
        )
        .await
        .unwrap();
        let thread = crate::test_support::seed_chat_thread(&engine.event_bus, "check env").await;
        let dir = engine.workspace_path().join("data/scripts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("helper.sh"), "echo $CRED_EXAMPLE").unwrap();

        for command in [
            "echo $CRED_EXAMPLE $OAUTH_GOOGLE_ACCESS_TOKEN",
            "sh data/scripts/helper.sh",
            "import os; print(os.environ.get('CRED_EXAMPLE'))",
        ] {
            let err = engine
                .build_tool_env_vars(thread, command)
                .await
                .unwrap_err();
            assert!(err.contains("lucidos proxy"), "{command}: {err}");
        }

        for allowed in ["env", "grep CRED_EXAMPLE data/scripts/notes.txt"] {
            let env = engine.build_tool_env_vars(thread, allowed).await.unwrap();
            assert!(
                !env.vars.iter().any(|(key, value)| key.starts_with("CRED_")
                    || key.starts_with("OAUTH_")
                    || value.contains("credential-canary")
                    || value.contains("oauth-canary")),
                "{allowed}"
            );
        }

        std::fs::write(dir.join("root.sh"), "env").unwrap();
        let sandbox = crate::runtime::agent_sandbox::Sandbox::unsandboxed();
        let scheduled = engine.build_script_env_vars(None, None).await;
        let (child, _, _, _) = run_shell_script_with_timeout(
            &sandbox,
            &dir.join("root.sh"),
            engine.workspace_path(),
            &scheduled.vars,
            crate::core::inherited_secret_env(),
            std::time::Duration::from_secs(10),
        )
        .await
        .unwrap();
        let output = String::from_utf8_lossy(&child.stdout);
        assert!(
            !output.contains("CRED_EXAMPLE=") && !output.contains("OAUTH_GOOGLE_ACCESS_TOKEN="),
            "{output}"
        );

        std::fs::write(dir.join("root.sh"), "echo $CRED_EXAMPLE").unwrap();
        let error = engine
            .execute_script("data/scripts/root.sh", &[], &[], None)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("lucidos proxy"), "{error}");

        let cards: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'UserQuestionAsked'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(cards, 0, "scripts never raise raw credential cards");

        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn shell_script_timeout_kills_child() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let sentinel = dir.join("sentinel");
        let script = dir.join("slow.sh");
        std::fs::write(
            &script,
            format!("sleep 3\ntouch '{}'\n", sentinel.display()),
        )
        .unwrap();

        let err = run_shell_script_with_timeout(
            &crate::runtime::agent_sandbox::Sandbox::unsandboxed(),
            &script,
            &dir,
            &[],
            &crate::core::InheritedSecretEnv::default(),
            std::time::Duration::from_millis(300),
        )
        .await
        .expect_err("script should time out");
        assert!(err.to_string().contains("timed out"), "got: {}", err);

        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        assert!(
            !sentinel.exists(),
            "sentinel was created — the timed-out shell child leaked (kill_on_drop missing)"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn script_group_stops_when_shell_exits_with_a_descendant_holding_stdout() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("slow.sh");
        std::fs::write(
            &script,
            "sleep 20 &\nchild=$!\n{ ps -o pid=,pgid=,nice= -p $$; echo $child; } > report\n",
        )
        .unwrap();

        let err = run_shell_script_with_timeout(
            &crate::runtime::agent_sandbox::Sandbox::unsandboxed(),
            &script,
            tmp.path(),
            &[],
            &crate::core::InheritedSecretEnv::default(),
            std::time::Duration::from_secs(3),
        )
        .await
        .expect_err("the descendant keeps stdout open past the deadline");
        assert!(err.to_string().contains("timed out"), "{err}");
        let report = std::fs::read_to_string(tmp.path().join("report")).unwrap();
        crate::runtime::spawn_env::assert_script_group_stopped(&report).await;
    }

    mod guard_tests {
        use super::*;

        #[test]
        fn script_environment_handles_stay_reachable_in_the_sandbox() {
            crate::test_support::install_agent_database_url();
            let workspace = tempfile::tempdir().unwrap();
            let env = engine_owned_script_env(
                workspace.path(),
                None,
                subprocess_origin_env_vars(Some(Uuid::new_v4()), 0, None),
            );
            crate::runtime::agent_sandbox::env_guard_tests::assert_spawn_env_reachable(
                workspace.path(),
                env,
            );
        }

        #[test]
        fn a_scheduled_script_result_leaves_through_the_secret_redaction() {
            let src = crate::test_support::source_scan::read_production_source(
                &crate::test_support::source_scan::engine_source("engine/engine_impl/scripts.rs"),
            );
            let at = src
                .find("crate::core::subprocess_secret_values(&env_vars,")
                .expect(
                    "execute_script must read the injected secrets before the env is moved \
                 into a runtime",
                );
            let end = src[at..]
                .find("pub async fn commit_dirty_logged(")
                .expect("execute_script is followed by commit_dirty_logged");
            let body = &src[at..at + end];
            assert_eq!(
                body.matches("crate::core::redact_subprocess_output(")
                    .count(),
                3,
                "the error, the refusal evidence and the output must all redact. A script \
             that dies mid-request prints the request it was making, so the error path is \
             the likelier leak."
            );
            assert!(body.contains("stored_secret_values("));
            assert!(
                src.contains("crate::core::InheritedSecrets::Strip(inherited)"),
                "a scheduled shell script must not inherit the engine's secrets"
            );
        }
    }
}
