use super::super::LucidosEngine;
use super::app_lint::app_lint_note_on_disk;
use super::files::{data_file_event, knowhow_size_note, DataFileChange};
use super::ToolTextResult;
use crate::core::apps::{announce_app_created, manifest_app_id};
use crate::core::pinned_path::PinnedPath;
use crate::engine::bash_background::TaskCommand;
use crate::engine::event_bus::{BusEvent, SystemEvent};
use crate::engine::tool_arguments::requested_packages;
use crate::engine::tools::bash::BashExt;
use crate::engine::tools::widgets::WidgetFitExt;
use crate::llm::tools::{BG_DEFAULT_TIMEOUT_SECS, BG_MAX_TIMEOUT_SECS};
use crate::runtime::agent_sandbox::Sandbox;
use std::path::{Path, PathBuf};

struct StagingTree(PathBuf);

impl StagingTree {
    fn data(&self) -> Result<PathBuf, String> {
        let data = self.0.join("data");
        if self.0.is_symlink() || data.is_symlink() {
            return Err(
                "The script replaced its staging folder with a symlink. No staged file was saved."
                    .into(),
            );
        }
        Ok(data)
    }
}

impl Drop for StagingTree {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn staged_destination(workspace: &Path, path: &str) -> Result<PinnedPath, String> {
    crate::core::data_access::pin_data_write(workspace, path)
        .map_err(|e| format!("Cannot write 'data/{path}', so no staged file was saved: {e}"))
}

/// A staged file as it stands in the run's own folder. A link anywhere below the
/// folder is refused, because the engine can read files that the script cannot.
fn staged_source(staging: &Path, path: &str) -> Result<PinnedPath, String> {
    crate::core::contained_path::pin_contained(staging, path)
        .filter(|src| src.real().ends_with(path))
        .ok_or_else(|| {
            format!("The staged file '{path}' became a symlink. No staged file was saved.")
        })
}

fn staged_write_events(
    created: &[String],
    updated: &[String],
    commit: &str,
    thread_id: uuid::Uuid,
    writer: crate::engine::event_bus::ArtifactWriter,
) -> Vec<SystemEvent> {
    let created = created.iter().map(|path| (path, false));
    let updated = updated.iter().map(|path| (path, true));
    created
        .chain(updated)
        .filter_map(|(path, existed)| match path.strip_prefix("artifacts/") {
            Some(artifact_path) => Some(SystemEvent::artifact_change(
                existed,
                artifact_path.to_string(),
                commit.to_string(),
                Some("run_python".to_string()),
                Some(thread_id),
                writer.clone(),
            )),
            None => data_file_event(path, DataFileChange::Written { commit }),
        })
        .collect()
}

#[easy_ext::ext(PythonExt)]
pub(crate) impl LucidosEngine {
    async fn execute_python_tool(
        &self,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
        device_id: Option<&str>,
        sandbox: &Sandbox,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let code = args["code"].as_str().unwrap_or("");
        let commit_message = args.get("commit_message").and_then(|v| v.as_str());

        let env = self.build_tool_env_vars(thread_id, code).await?;

        if let Err(e) = self
            .python_runtime
            .ensure_packages(sandbox, &requested_packages(args))
            .await
        {
            return Err(format!("installing packages: {}", e).into());
        }

        let mut secrets =
            crate::core::subprocess_secret_values(&env.vars, crate::core::inherited_secret_env());
        match crate::core::credentials::stored_secret_values(self.pool()).await {
            Ok(stored) => secrets.extend(stored),
            Err(e) => {
                log_legacy!("[Python] Could not read stored secrets to mask tool output: {e}")
            }
        }
        let run_id = uuid::Uuid::new_v4().to_string();
        let staging = StagingTree(self.workspace_path().join(".lucidos/staging").join(&run_id));

        let earlier_edits = self
            .artifact_manager
            .keep_before_command(Some(thread_id))
            .await;
        let exec_result = execute_staged_and_clean_up_on_failure(
            self.python_runtime.as_ref(),
            sandbox,
            code,
            env.vars.clone(),
            &staging.0,
        )
        .await;
        match crate::core::credentials::stored_secret_values(self.pool()).await {
            Ok(stored) => secrets.extend(stored),
            Err(e) => {
                log_legacy!("[Python] Could not read stored secrets to mask tool output: {e}")
            }
        }
        let output = match exec_result {
            Ok(output) => output,
            Err(e) => {
                let failed = crate::core::redact_subprocess_output(&e.to_string(), &secrets);
                return Err(earlier_edits.note_after(failed).into());
            }
        };

        let data_staging = staging.data()?;
        let mut created = Vec::new();
        let mut updated = Vec::new();
        let mut not_kept = crate::core::keep_before_change::NotKept::default();

        if data_staging.exists() {
            let data_dir = self.workspace_path().join("data");
            Self::collect_staged_files(
                &data_staging,
                &data_staging,
                &data_dir,
                &mut created,
                &mut updated,
            )?;

            if !created.is_empty() || !updated.is_empty() {
                let writer = crate::core::artifact_writer::ArtifactWriterOrigin::Thread(thread_id)
                    .resolve(self.event_bus.pool())
                    .await?;

                let held = self.lock_workspace_repo().await;
                let copies = created
                    .iter()
                    .chain(updated.iter())
                    .map(|path| {
                        let dst = staged_destination(self.workspace_path(), path)?;
                        Ok((staged_source(&data_staging, path)?, dst))
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                let absent_apps: Vec<&str> = created
                    .iter()
                    .chain(updated.iter())
                    .filter_map(|path| manifest_app_id(path))
                    .filter(|id| !self.app_manager.app_exists(id))
                    .collect();
                let targets: Vec<PinnedPath> = copies.iter().map(|(_, dst)| dst.clone()).collect();
                let kept = crate::core::keep_before_change::keep_before_change(
                    self.workspace_path(),
                    &held,
                    &targets,
                    crate::core::keep_before_change::UpcomingChange::Replace,
                )
                .await?;
                let copied = copies.iter().try_for_each(|(src, dst)| {
                    commit_staged_file(src, dst).map_err(|e| {
                        format!(
                            "Failed to commit staged file {} -> {}: {}",
                            src.named().display(),
                            dst.named().display(),
                            e
                        )
                    })
                });
                for id in absent_apps {
                    if self.app_manager.app_exists(id) {
                        announce_app_created(&self.event_bus, self.workspace_path(), id, None)
                            .await;
                    }
                }
                copied?;

                let all_paths: Vec<String> =
                    created.iter().chain(updated.iter()).cloned().collect();
                let message = commit_message.unwrap_or("Python script output");
                let commit_sha = self
                    .artifact_manager
                    .commit_data_paths(&held, &all_paths, message)
                    .await
                    .map_err(|e| format!("Git commit failed: {}", e))?;
                not_kept = kept.into_not_kept();
                drop(held);

                for path in created.iter().chain(updated.iter()) {
                    if let Some(artifact_path) = path.strip_prefix("artifacts/") {
                        self.user_profile
                            .artifact_written_on_disk(self.workspace_path(), artifact_path)
                            .await;
                    }
                }

                for event in staged_write_events(&created, &updated, &commit_sha, thread_id, writer)
                {
                    self.event_bus.emit(BusEvent::System(event)).await?;
                }
            }
        }

        let mut response = output;
        if !created.is_empty() || !updated.is_empty() {
            response.push_str("\n\n[FILES]");
            for path in &created {
                response.push_str(&format!("\n  created: data/{}", path));
            }
            for path in &updated {
                response.push_str(&format!("\n  updated: data/{}", path));
            }
            response = not_kept.note_after(response);
            let data_dir = self.workspace_path().join(crate::core::DATA_DIR);
            for path in created.iter().chain(updated.iter()) {
                response.push_str(&app_lint_note_on_disk(&data_dir, path).unwrap_or_default());
                response.push_str(&knowhow_size_note(&data_dir, path));
            }
            let written = created.iter().chain(updated.iter()).map(String::as_str);
            response.push_str(&self.widget_fit_notes(written, thread_id, device_id).await);
        }

        let response = earlier_edits.note_after(response);
        Ok(crate::core::redact_subprocess_output(&response, &secrets))
    }

    async fn execute_python_background_tool(
        &self,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
        sandbox: &Sandbox,
    ) -> ToolTextResult {
        let code = match args.get("code").and_then(|v| v.as_str()) {
            Some(c) if !c.is_empty() => c,
            _ => return Err("Error: code is required".to_string()),
        };

        let timeout_secs = args
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(BG_DEFAULT_TIMEOUT_SECS)
            .min(BG_MAX_TIMEOUT_SECS);

        let env = self
            .build_tool_env_vars(thread_id, code)
            .await
            .map_err(|refusal| format!("Error: {refusal}"))?;

        if let Err(e) = self.python_runtime.ensure_venv(sandbox).await {
            return Err(format!("Error: failed to prepare python venv: {}", e));
        }

        if let Err(e) = self
            .python_runtime
            .ensure_packages(sandbox, &requested_packages(args))
            .await
        {
            return Err(format!("Error: installing packages: {}", e));
        }

        let run_id = uuid::Uuid::new_v4().to_string();
        let exhaust = self.workspace_path().join(".lucidos/exhaust");
        let script_dir = exhaust.join(&run_id);
        let script_path = script_dir.join("script.py");
        crate::core::contained_path::pin_contained(&exhaust, format!("{run_id}/script.py"))
            .ok_or_else(|| std::io::Error::other("its folder is a symlink"))
            .and_then(|script| script.write(code))
            .map_err(|e| {
                format!(
                    "Error: failed to write script to {}: {}",
                    crate::core::home_path::abbreviate(&script_path),
                    e
                )
            })?;

        let command =
            build_python_background_command(self.python_runtime.python_bin(), &script_path);

        let command = TaskCommand::live(&command, self.workspace_path(), &env.vars);
        self.launch_background_tool(sandbox, thread_id, command, timeout_secs, args)
            .await
            .inspect_err(|_| {
                std::fs::remove_dir_all(&script_dir).ok();
            })
    }

    fn collect_staged_files(
        base: &std::path::Path,
        dir: &std::path::Path,
        workspace_data: &std::path::Path,
        created: &mut Vec<String>,
        updated: &mut Vec<String>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if !dir.exists() {
            return Ok(());
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                Self::collect_staged_files(base, &path, workspace_data, created, updated)?;
            } else {
                let relative = path
                    .strip_prefix(base)
                    .map_err(|e| format!("Path strip failed: {}", e))?
                    .to_string_lossy()
                    .to_string();
                if workspace_data.join(&relative).exists() {
                    updated.push(relative);
                } else {
                    created.push(relative);
                }
            }
        }
        Ok(())
    }
}

pub async fn execute_staged_and_clean_up_on_failure(
    python_runtime: &dyn crate::runtime::PythonBackend,
    sandbox: &Sandbox,
    code: &str,
    env_vars: Vec<(String, String)>,
    staging_dir: &std::path::Path,
) -> Result<String, String> {
    match python_runtime
        .execute_staged(sandbox, code, env_vars, staging_dir)
        .await
    {
        Ok(output) => Ok(output),
        Err(e) => {
            std::fs::remove_dir_all(staging_dir).ok();
            Err(e)
        }
    }
}

/// The destination keeps its own mode, and a new file follows the umask. The
/// staged copy's mode never carries over.
fn commit_staged_file(src: &PinnedPath, dst: &PinnedPath) -> std::io::Result<()> {
    let mut from = src.open()?;
    std::io::copy(&mut from, &mut dst.open_for_write()?).map(drop)
}

fn sh_quote(path: &std::path::Path) -> String {
    let s = path.to_string_lossy();
    if !s.contains('\'') {
        format!("'{}'", s)
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

pub fn build_python_background_command(
    python_bin: &std::path::Path,
    script_path: &std::path::Path,
) -> String {
    format!("{} {}", sh_quote(python_bin), sh_quote(script_path))
}

#[cfg(test)]
mod tests {
    use super::PythonExt;
    use super::{
        build_python_background_command, commit_staged_file, sh_quote, staged_write_events,
    };
    use crate::core::pinned_path::PinnedPath;
    use crate::engine::event_bus::SystemEvent;

    #[test]
    fn staged_writes_announce_in_the_shape_every_other_writer_uses() {
        let thread = uuid::Uuid::new_v4();
        let created = vec![
            "artifacts/fare-watch/fares.json".to_string(),
            "apps/habit-tracker/state.json".to_string(),
        ];
        let updated = vec![
            "artifacts/notes.md".to_string(),
            "knowhow/fares.md".to_string(),
        ];
        let events = staged_write_events(
            &created,
            &updated,
            "abc123",
            thread,
            crate::engine::event_bus::ArtifactWriter::Thread,
        );

        let shapes: Vec<(String, String)> = events
            .iter()
            .map(|event| match event {
                SystemEvent::ArtifactCreated { artifact_path, .. } => {
                    ("ArtifactCreated".into(), artifact_path.clone())
                }
                SystemEvent::ArtifactUpdated { artifact_path, .. } => {
                    ("ArtifactUpdated".into(), artifact_path.clone())
                }
                SystemEvent::DataFileWritten { path, .. } => {
                    ("DataFileWritten".into(), path.clone())
                }
                other => panic!("unexpected event {other:?}"),
            })
            .collect();
        assert_eq!(
            shapes,
            vec![
                ("ArtifactCreated".into(), "fare-watch/fares.json".into()),
                (
                    "DataFileWritten".into(),
                    "apps/habit-tracker/state.json".into()
                ),
                ("ArtifactUpdated".into(), "notes.md".into()),
                ("DataFileWritten".into(), "knowhow/fares.md".into()),
            ]
        );

        for event in &events {
            match event {
                SystemEvent::ArtifactCreated { writer, .. }
                | SystemEvent::ArtifactUpdated { writer, .. } => assert_eq!(
                    writer.as_ref(),
                    Some(&crate::engine::event_bus::ArtifactWriter::Thread)
                ),
                _ => {}
            }
        }
        let SystemEvent::ArtifactCreated {
            source,
            writer_thread_id,
            commit,
            ..
        } = &events[0]
        else {
            unreachable!()
        };
        assert_eq!(source.as_deref(), Some("run_python"));
        assert_eq!(*writer_thread_id, Some(thread));
        assert_eq!(commit, "abc123");
        let SystemEvent::DataFileWritten { commit, .. } = &events[1] else {
            unreachable!()
        };
        assert_eq!(commit.as_deref(), Some("abc123"));
    }

    use std::path::PathBuf;
    use tempfile::tempdir;

    fn pin(path: &std::path::Path) -> PinnedPath {
        PinnedPath::resolve(path).unwrap()
    }

    #[cfg(unix)]
    fn mode_of(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn write_with_mode(path: &std::path::Path, contents: &str, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, contents).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn commit_staged_file_keeps_the_existing_destination_mode() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("staged.json");
        let dst = tmp.path().join("data.json");
        write_with_mode(&dst, "{\"old\":true}", 0o644);
        write_with_mode(&src, "{\"new\":true}", 0o600);

        commit_staged_file(&pin(&src), &pin(&dst)).unwrap();

        assert_eq!(
            mode_of(&dst),
            0o644,
            "destination mode must survive a commit"
        );
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "{\"new\":true}");
        assert_eq!(mode_of(&src), 0o600, "the staged copy is left alone");
    }

    #[cfg(unix)]
    #[test]
    fn commit_staged_file_gives_a_new_file_a_umask_respecting_mode() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("staged.txt");
        let dst = tmp.path().join("brand-new.txt");
        write_with_mode(&src, "hello", 0o600);

        let reference = tmp.path().join("reference.txt");
        std::fs::write(&reference, "x").unwrap();
        let expected = mode_of(&reference);

        commit_staged_file(&pin(&src), &pin(&dst)).unwrap();

        assert_eq!(mode_of(&dst), expected, "a new file follows the umask");
        if expected != 0o600 {
            assert_ne!(
                mode_of(&dst),
                0o600,
                "a new file must not inherit the staged copy's private mode"
            );
        }
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "hello");
    }

    #[test]
    fn sh_quote_wraps_plain_path_in_single_quotes() {
        let q = sh_quote(&PathBuf::from("/tmp/foo/bar"));
        assert_eq!(q, "'/tmp/foo/bar'");
    }

    #[test]
    fn sh_quote_handles_path_with_spaces() {
        let q = sh_quote(&PathBuf::from("/Users/me/my ws"));
        assert_eq!(q, "'/Users/me/my ws'");
    }

    #[test]
    fn sh_quote_escapes_embedded_single_quote() {
        let q = sh_quote(&PathBuf::from("/tmp/it's/here"));
        assert_eq!(q, "'/tmp/it'\\''s/here'");
    }

    #[test]
    fn build_python_background_command_joins_interpreter_and_script() {
        let cmd = build_python_background_command(
            &PathBuf::from("/ws/.lucidos/runtime/python/venv/bin/python"),
            &PathBuf::from("/ws/.lucidos/exhaust/abc/script.py"),
        );
        assert_eq!(
            cmd,
            "'/ws/.lucidos/runtime/python/venv/bin/python' '/ws/.lucidos/exhaust/abc/script.py'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn collecting_staged_files_never_follows_a_symlink() {
        let tmp = tempdir().unwrap();
        let staging = tmp.path().join("staging");
        let host = tmp.path().join("host");
        std::fs::create_dir_all(staging.join("sub")).unwrap();
        std::fs::create_dir_all(&host).unwrap();
        std::fs::write(host.join("passwd"), "host file").unwrap();
        std::fs::write(staging.join("sub/real.txt"), "staged").unwrap();
        std::os::unix::fs::symlink(&host, staging.join("dir_link")).unwrap();
        std::os::unix::fs::symlink(host.join("passwd"), staging.join("file_link")).unwrap();
        std::os::unix::fs::symlink(&staging, staging.join("sub/loop")).unwrap();

        let data = tmp.path().join("data");
        let (mut created, mut updated) = (Vec::new(), Vec::new());
        <crate::engine::LucidosEngine as PythonExt>::collect_staged_files(
            &staging,
            &staging,
            &data,
            &mut created,
            &mut updated,
        )
        .unwrap();

        assert_eq!(created, vec!["sub/real.txt".to_string()]);
        assert!(updated.is_empty());
    }

    #[cfg(unix)]
    mod planted_link_tests {
        use super::PythonExt;
        use crate::core::pinned_path::swap_hook::before_next_use;
        use crate::engine::LucidosEngine;
        use crate::runtime::agent_sandbox::Sandbox;
        use crate::runtime::PythonBackend;
        use crate::test_support::{setup_test_db, teardown_test_db};
        use std::os::unix::fs::symlink;
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        const PROTECTED_BEFORE: &str = "/home/u/vault\n";

        struct ScriptedPython<F> {
            python_bin: PathBuf,
            script: F,
        }

        #[async_trait::async_trait]
        impl<F: Fn(&Path) + Send + Sync> PythonBackend for ScriptedPython<F> {
            fn python_bin(&self) -> &Path {
                &self.python_bin
            }

            async fn ensure_venv(&self, _sandbox: &Sandbox) -> Result<(), String> {
                Ok(())
            }

            async fn ensure_packages(
                &self,
                _sandbox: &Sandbox,
                _packages: &[&str],
            ) -> Result<(), String> {
                Ok(())
            }

            async fn execute_file_with_env(
                &self,
                _sandbox: &Sandbox,
                _script_path: &Path,
                _env_vars: Vec<(String, String)>,
            ) -> Result<crate::core::script_output::ScriptSuccess, String> {
                Err("run_python never runs a file in place".into())
            }

            async fn execute_staged(
                &self,
                _sandbox: &Sandbox,
                _code: &str,
                _env_vars: Vec<(String, String)>,
                staging_dir: &Path,
            ) -> Result<String, String> {
                (self.script)(&staging_dir.join("data"));
                Ok("done".into())
            }
        }

        struct Workspace {
            _dir: tempfile::TempDir,
            root: PathBuf,
        }

        impl Workspace {
            fn new() -> Self {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path().canonicalize().unwrap();
                std::fs::create_dir_all(root.join("data/artifacts")).unwrap();
                std::fs::create_dir_all(root.join(".lucidos")).unwrap();
                std::fs::write(root.join(".lucidos/private-paths"), PROTECTED_BEFORE).unwrap();
                Self { _dir: dir, root }
            }

            fn protected(&self) -> PathBuf {
                self.root.join(".lucidos/private-paths")
            }

            fn artifact(&self, name: &str) -> PathBuf {
                self.root.join("data/artifacts").join(name)
            }

            fn assert_protected_file_unchanged(&self) {
                assert_eq!(
                    std::fs::read_to_string(self.protected()).unwrap(),
                    PROTECTED_BEFORE,
                    "the engine wrote through a planted link"
                );
            }

            fn assert_no_staging_left(&self) {
                let left = std::fs::read_dir(self.root.join(".lucidos/staging"))
                    .map(|entries| entries.count())
                    .unwrap_or(0);
                assert_eq!(left, 0, "the run must remove its staging tree");
            }

            async fn run_python(
                &self,
                script: impl Fn(&Path) + Send + Sync + 'static,
            ) -> Result<String, String> {
                let (pool, db) = setup_test_db().await;
                let mut engine = engine_on(&db, &self.root).await;
                engine.python_runtime = Arc::new(ScriptedPython {
                    python_bin: self.root.join("python"),
                    script,
                });
                let result = engine
                    .execute_python_tool(
                        &serde_json::json!({ "code": "pass" }),
                        uuid::Uuid::new_v4(),
                        None,
                        &Sandbox::unsandboxed(),
                    )
                    .await
                    .map_err(|e| e.to_string());
                engine.pool.close().await;
                pool.close().await;
                teardown_test_db(&db).await;
                result
            }
        }

        #[tokio::test]
        async fn a_commit_made_before_run_python_survives_its_wipe() {
            use crate::core::history_copy::HistoryCopy;
            use crate::core::repository_lock::MAIN_LOCKS;
            let test = concat!(
                module_path!(),
                "::a_commit_made_before_run_python_survives_its_wipe"
            );
            let test = test.split_once("::").unwrap().1;
            if !crate::test_support::in_engine_child(test).await {
                return;
            }
            let ws = Workspace::new();
            let sh = |root: &Path, script: &str| {
                let done = std::process::Command::new("sh")
                    .args(["-ec", script])
                    .current_dir(root)
                    .status();
                assert!(done.unwrap().success(), "{script}");
            };
            sh(
                &ws.root,
                "git init -q -b main && echo late > data/artifacts/late.md && git add data && \
                 git -c user.name=T -c user.email=t@example.com commit -qm late",
            );
            let (copy, mut reports) = HistoryCopy::new(ws.root.clone());
            MAIN_LOCKS.protect(copy);

            let root = ws.root.clone();
            let _ = ws.run_python(move |_| sh(&root, "rm -rf .git data")).await;

            drop(crate::core::repository_lock::lock_workspace_repo().await);
            assert!(reports.try_recv().expect("the wipe is seen").result.is_ok());
            let late = std::fs::read_to_string(ws.artifact("late.md")).unwrap();
            assert_eq!(late, "late\n");
        }

        #[tokio::test]
        async fn a_new_app_is_announced_even_when_the_run_then_fails() {
            use crate::engine::event_bus::{BusEvent, SystemEvent};
            for broken in ["nothing", "a later copy", "the commit"] {
                let ws = Workspace::new();
                let (pool, db) = setup_test_db().await;
                let mut engine = engine_on(&db, &ws.root).await;
                engine.python_runtime = Arc::new(ScriptedPython {
                    python_bin: ws.root.join("python"),
                    script: |data: &Path| {
                        std::fs::create_dir_all(data.join("apps/clock")).unwrap();
                        let manifest = r#"{"name":"Clock","description":""}"#;
                        std::fs::write(data.join("apps/clock/manifest.json"), manifest).unwrap();
                        std::fs::create_dir_all(data.join("knowhow")).unwrap();
                        std::fs::write(data.join("knowhow/note.md"), "note").unwrap();
                    },
                });
                match broken {
                    "a later copy" => {
                        std::fs::create_dir_all(ws.root.join("data/knowhow/note.md/taken")).unwrap()
                    }
                    "the commit" => std::fs::write(ws.root.join(".git/index.lock"), "").unwrap(),
                    _ => {}
                }
                let mut rx = engine.event_bus.subscribe();
                let result = engine
                    .execute_python_tool(
                        &serde_json::json!({ "code": "pass" }),
                        uuid::Uuid::new_v4(),
                        None,
                        &Sandbox::unsandboxed(),
                    )
                    .await;
                assert_eq!(result.is_ok(), broken == "nothing", "{broken}: {result:?}");
                let mut created = 0;
                while let Ok(emitted) = rx.try_recv() {
                    created += usize::from(matches!(&emitted.typed,
                        BusEvent::System(SystemEvent::AppCreated { app_id, .. }) if app_id == "clock"));
                }
                assert_eq!(created, 1, "{broken}");
                engine.pool.close().await;
                pool.close().await;
                teardown_test_db(&db).await;
            }
        }

        async fn engine_on(db: &str, workspace: &Path) -> LucidosEngine {
            LucidosEngine::new(
                workspace.to_path_buf(),
                &crate::test_support::test_db_url(db),
                crate::llm::ProviderBuildContext {
                    default_model: "mock".into(),
                    model_is_mock: true,
                    vertex_project_id: String::new(),
                    vertex_location: crate::llm::vertex_defaults::location_handle(String::new()),
                    vertex_token_cache: None,
                    model_registry: Default::default(),
                    not_served: Default::default(),
                    claude_gateway_access: None,
                    chatgpt_plan_access: None,
                    github_copilot_token_cache: None,
                },
                Arc::new(crate::engine::agent_host::NoAgentHost::default()),
                Box::new(crate::engine::provider_test_support::TestProviders::default()),
            )
            .await
            .unwrap()
        }

        fn stage(staged_data: &Path, relative: &str, content: &str) {
            let path = staged_data.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }

        #[tokio::test]
        async fn run_python_refuses_a_destination_linked_to_a_protected_file() {
            let ws = Workspace::new();
            let (target, link) = (ws.protected(), ws.artifact("report.md"));
            let result = ws
                .run_python(move |staged| {
                    symlink(&target, &link).unwrap();
                    stage(staged, "artifacts/report.md", "planted");
                })
                .await;

            ws.assert_protected_file_unchanged();
            let err = result.expect_err("a linked destination must refuse the run");
            assert!(err.contains("report.md"), "names the file: {err}");
            ws.assert_no_staging_left();
        }

        #[tokio::test]
        async fn run_python_never_lands_a_file_inside_git() {
            for staged_path in ["artifacts/repo/.git/config", "artifacts/repo/linked/config"] {
                let ws = Workspace::new();
                let git = ws.artifact("repo/.git");
                std::fs::create_dir_all(&git).unwrap();
                symlink(".git", ws.artifact("repo/linked")).unwrap();
                let result = ws
                    .run_python(move |staged| stage(staged, staged_path, "planted"))
                    .await;

                assert!(!git.join("config").exists(), "{staged_path} landed");
                result.expect_err("a destination inside .git must refuse the run");
                ws.assert_no_staging_left();
            }
        }

        #[tokio::test]
        async fn run_python_refuses_a_destination_under_a_linked_folder() {
            let ws = Workspace::new();
            let (target, link) = (ws.root.join(".lucidos"), ws.artifact("reports"));
            let result = ws
                .run_python(move |staged| {
                    symlink(&target, &link).unwrap();
                    stage(staged, "artifacts/reports/private-paths", "planted");
                })
                .await;

            ws.assert_protected_file_unchanged();
            result.expect_err("a linked parent folder must refuse the run");
            ws.assert_no_staging_left();
        }

        #[tokio::test]
        async fn run_python_never_creates_the_target_of_a_dangling_link() {
            let ws = Workspace::new();
            let target = ws.root.join(".lucidos/planted.json");
            let (missing, link) = (target.clone(), ws.artifact("report.md"));
            let result = ws
                .run_python(move |staged| {
                    symlink(&missing, &link).unwrap();
                    stage(staged, "artifacts/report.md", "planted");
                })
                .await;

            assert!(!target.exists(), "the engine created a protected file");
            result.expect_err("a dangling link must refuse the run");
            ws.assert_no_staging_left();
        }

        #[tokio::test]
        async fn one_linked_destination_keeps_the_whole_batch_out() {
            let ws = Workspace::new();
            std::fs::write(ws.artifact("existing.md"), "before").unwrap();
            let (target, link) = (ws.protected(), ws.artifact("m-linked.md"));
            let result = ws
                .run_python(move |staged| {
                    symlink(&target, &link).unwrap();
                    for name in ["a-new.md", "existing.md", "m-linked.md", "z-new.md"] {
                        stage(staged, &format!("artifacts/{name}"), "planted");
                    }
                })
                .await;

            ws.assert_protected_file_unchanged();
            result.expect_err("one linked destination must refuse the batch");
            assert_eq!(
                std::fs::read_to_string(ws.artifact("existing.md")).unwrap(),
                "before"
            );
            for name in ["a-new.md", "z-new.md"] {
                assert!(!ws.artifact(name).exists(), "{name} landed");
            }
            ws.assert_no_staging_left();
        }

        #[tokio::test]
        async fn run_python_refuses_a_data_folder_relinked_onto_protected_files() {
            let ws = Workspace::new();
            let root = ws.root.clone();
            let result = ws
                .run_python(move |staged| {
                    std::fs::rename(root.join("data"), root.join("moved")).unwrap();
                    symlink(root.join(".lucidos"), root.join("data")).unwrap();
                    stage(staged, "private-paths", "planted");
                })
                .await;

            ws.assert_protected_file_unchanged();
            result.expect_err("a protected target must refuse the run");
            ws.assert_no_staging_left();
        }

        /// Put a link to `target` in place of `folder`, just before the engine
        /// uses `file` inside it. The flag tells that it happened.
        fn swap_before_use(folder: PathBuf, file: &str, target: PathBuf, ran: Arc<AtomicBool>) {
            before_next_use(&folder.join(file), move || {
                std::fs::rename(&folder, folder.with_extension("aside")).unwrap();
                symlink(target, folder).unwrap();
                ran.store(true, Ordering::SeqCst);
            });
        }

        #[tokio::test]
        async fn run_python_never_writes_through_a_folder_swapped_during_the_copy() {
            let ws = Workspace::new();
            let (target, folder) = (ws.root.join(".lucidos"), ws.artifact("reports"));
            std::fs::create_dir(&folder).unwrap();
            let ran = Arc::new(AtomicBool::new(false));
            let flag = ran.clone();
            let result = ws
                .run_python(move |staged| {
                    stage(staged, "artifacts/reports/private-paths", "planted");
                    let (folder, target) = (folder.clone(), target.clone());
                    swap_before_use(folder, "private-paths", target, flag.clone());
                })
                .await;

            assert!(ran.load(Ordering::SeqCst), "the swap never ran");
            ws.assert_protected_file_unchanged();
            result.expect_err("a swapped folder must refuse the run");
            ws.assert_no_staging_left();
        }

        #[tokio::test]
        async fn run_python_never_copies_a_staged_file_swapped_for_a_hidden_one() {
            let ws = Workspace::new();
            let hidden = tempfile::tempdir().unwrap();
            stage(hidden.path(), "token.txt", "hidden");
            let target = hidden.path().to_path_buf();
            let ran = Arc::new(AtomicBool::new(false));
            let flag = ran.clone();
            let result = ws
                .run_python(move |staged| {
                    stage(staged, "artifacts/token.txt", "planted");
                    let folder = staged.join("artifacts");
                    swap_before_use(folder, "token.txt", target.clone(), flag.clone());
                })
                .await;

            assert!(ran.load(Ordering::SeqCst), "the swap never ran");
            assert!(
                !ws.artifact("token.txt").exists(),
                "the hidden file reached data/"
            );
            result.expect_err("a swapped staged file must refuse the run");
            ws.assert_no_staging_left();
        }

        #[tokio::test]
        async fn run_python_never_copies_hidden_files_through_a_linked_staging_folder() {
            for replace_run_folder in [false, true] {
                let ws = Workspace::new();
                let hidden = tempfile::tempdir().unwrap();
                let source = hidden.path().to_path_buf();
                stage(&source, "data/artifacts/token.txt", "hidden");
                let result = ws
                    .run_python(move |staged| {
                        let run_folder = staged.parent().unwrap();
                        std::fs::create_dir_all(run_folder).unwrap();
                        if replace_run_folder {
                            std::fs::remove_dir(run_folder).unwrap();
                            symlink(&source, run_folder).unwrap();
                        } else {
                            symlink(source.join("data"), staged).unwrap();
                        }
                    })
                    .await;

                assert!(
                    !ws.artifact("token.txt").exists(),
                    "the engine copied a hidden file into data/"
                );
                let err = result.expect_err("a linked staging folder must refuse the run");
                assert!(err.contains("staging folder"), "names the cause: {err}");
                assert!(
                    hidden.path().join("data/artifacts/token.txt").exists(),
                    "the cleanup deleted through the link"
                );
                ws.assert_no_staging_left();
            }
        }

        #[tokio::test]
        async fn run_python_lands_files_when_data_lives_on_another_volume() {
            let ws = Workspace::new();
            let volume = tempfile::tempdir().unwrap();
            let moved = volume.path().join("data");
            std::fs::rename(ws.root.join("data"), &moved).unwrap();
            symlink(&moved, ws.root.join("data")).unwrap();

            ws.run_python(|staged| stage(staged, "artifacts/reports/new.md", "hello"))
                .await
                .expect("a linked data folder is a supported layout");

            assert_eq!(
                std::fs::read_to_string(moved.join("artifacts/reports/new.md")).unwrap(),
                "hello"
            );
            ws.assert_no_staging_left();
        }

        fn in_history(root: &Path, path: &str) -> Vec<String> {
            let repo = git2::Repository::open(root).unwrap();
            let mut walk = repo.revwalk().unwrap();
            walk.push_head().unwrap();
            let trees = walk.map(|id| repo.find_commit(id.unwrap()).unwrap().tree().unwrap());
            let entries = trees.filter_map(|tree| tree.get_path(Path::new(path)).ok());
            entries
                .map(|entry| repo.find_blob(entry.id()).unwrap().content().to_vec())
                .map(|text| String::from_utf8(text).unwrap())
                .collect()
        }

        #[tokio::test]
        async fn run_python_keeps_an_edit_its_script_replaces_without_staging() {
            let ws = Workspace::new();
            let note = ws.artifact("note.md");
            std::fs::write(&note, "an edit nobody committed").unwrap();

            let reply = ws
                .run_python(move |_| std::fs::write(&note, "replaced").unwrap())
                .await
                .unwrap();

            assert_eq!(reply, "done");
            assert_eq!(
                in_history(&ws.root, "data/artifacts/note.md"),
                ["an edit nobody committed"]
            );
        }

        #[tokio::test]
        async fn run_python_keeps_uncommitted_edits_and_names_ignored_ones() {
            let ws = Workspace::new();
            stage(&ws.root.join("data"), ".gitignore", "*.secret\n");
            for name in ["a.md", "b.md", "c.secret"] {
                std::fs::write(ws.artifact(name), format!("edit of {name}")).unwrap();
            }
            let out = ws
                .run_python(|staged| {
                    for name in ["a.md", "b.md", "c.secret"] {
                        stage(staged, &format!("artifacts/{name}"), "after");
                    }
                })
                .await
                .unwrap();

            for name in ["a.md", "b.md"] {
                let texts = in_history(&ws.root, &format!("data/artifacts/{name}"));
                assert_eq!(texts[..2], ["after".to_string(), format!("edit of {name}")]);
            }
            assert!(out.contains("No copy of the old version"), "{out}");
            assert!(out.contains("c.secret`"), "{out}");
            assert!(in_history(&ws.root, "data/artifacts/c.secret").is_empty());
        }

        #[tokio::test]
        async fn run_python_changes_no_file_when_one_cannot_be_kept() {
            use std::os::unix::fs::PermissionsExt;
            let ws = Workspace::new();
            std::fs::write(ws.artifact("a.md"), "edit").unwrap();
            std::fs::write(ws.artifact("b.md"), "edit").unwrap();
            let write_only = std::fs::Permissions::from_mode(0o200);
            std::fs::set_permissions(ws.artifact("b.md"), write_only).unwrap();
            let refused = ws
                .run_python(|staged| {
                    stage(staged, "artifacts/a.md", "after");
                    stage(staged, "artifacts/b.md", "after");
                })
                .await
                .unwrap_err();

            assert!(refused.contains("Nothing was written"), "{refused}");
            assert_eq!(
                std::fs::read_to_string(ws.artifact("a.md")).unwrap(),
                "edit"
            );
        }

        #[tokio::test]
        async fn run_python_still_lands_ordinary_new_and_updated_files() {
            let ws = Workspace::new();
            std::fs::write(ws.artifact("existing.md"), "before").unwrap();
            let out = ws
                .run_python(|staged| {
                    stage(staged, "artifacts/existing.md", "after");
                    stage(staged, "artifacts/reports/new.md", "hello");
                })
                .await
                .expect("ordinary writes must land");

            assert!(out.contains("updated: data/artifacts/existing.md"), "{out}");
            assert!(
                out.contains("created: data/artifacts/reports/new.md"),
                "{out}"
            );
            assert_eq!(
                std::fs::read_to_string(ws.artifact("existing.md")).unwrap(),
                "after"
            );
            assert_eq!(
                std::fs::read_to_string(ws.artifact("reports/new.md")).unwrap(),
                "hello"
            );
            ws.assert_no_staging_left();
        }
    }

    mod guard_tests {
        fn production_src() -> String {
            crate::test_support::source_scan::read_production_source(
                &crate::test_support::source_scan::engine_source("engine/tools/python.rs"),
            )
        }

        #[test]
        fn both_python_tool_exits_leave_through_the_secret_redaction() {
            let src = production_src();
            let at = src
                .find("async fn execute_python_tool")
                .expect("execute_python_tool is still here");
            let end = src[at..]
                .find("async fn execute_python_background_tool(")
                .expect("execute_python_tool is still followed by the background tool");
            let body = &src[at..at + end];
            assert_eq!(
                body.matches("redact_subprocess_output(").count(),
                2,
                "both the Ok and the Err exit of execute_python_tool must go through \
             `core::redact_subprocess_output`. A traceback carries the script's stderr, \
             which is where an echoed credential lands."
            );
            assert!(body.contains("subprocess_secret_values(&env.vars,"));
            assert!(body.contains("stored_secret_values("));
        }

        #[test]
        fn the_workspace_lock_spans_the_copy_through_the_commit() {
            let src = production_src();
            let at = src
                .find("async fn execute_python_tool")
                .expect("execute_python_tool is still here");
            let end = src[at..]
                .find("async fn execute_python_background_tool(")
                .expect("execute_python_tool is still followed by the background tool");
            let body = &src[at..at + end];
            assert_eq!(body.matches("lock_workspace_repo()").count(), 1);
            let lock = body.find("lock_workspace_repo()").unwrap();
            let keep = body.find("keep_before_change(").unwrap();
            let first_copy = body.find("commit_staged_file(").unwrap();
            let commit = body.find("commit_data_paths(").unwrap();
            let release = body.find("drop(held)").expect("the lock is released");
            assert!(lock < keep, "the lock must precede the keep");
            assert!(keep < first_copy, "every old version is kept first");
            assert!(commit < release, "the lock must outlive the commit");
        }

        #[test]
        fn the_profile_refresh_runs_before_the_staged_write_events() {
            let src = production_src();
            let at = src
                .find("async fn execute_python_tool")
                .expect("execute_python_tool is still here");
            let end = src[at..]
                .find("async fn execute_python_background_tool(")
                .expect("execute_python_tool is still followed by the background tool");
            let body = &src[at..at + end];
            let refresh = body.find("artifact_written_on_disk(").unwrap();
            let emit = body.find("staged_write_events(").unwrap();
            assert!(refresh < emit, "the refresh must come before the emits");
        }

        #[test]
        fn a_failed_background_spawn_removes_the_script_directory() {
            let src = production_src();
            let at = src
                .find("async fn execute_python_background_tool(")
                .expect("the background tool is still here");
            let body = &src[at..];
            let spawn = body.find("launch_background_tool(").unwrap();
            let failed = spawn + body[spawn..].find(".inspect_err(").unwrap();
            let cleanup = body[failed..]
                .find("remove_dir_all(&script_dir)")
                .expect("the spawn failure arm removes the script directory");
            assert!(cleanup < 80, "the cleanup must sit in the failure arm");
        }

        #[test]
        fn run_python_executes_through_the_cleaning_wrapper() {
            let src = production_src();
            let at = src
                .find("async fn execute_python_tool")
                .expect("execute_python_tool is still here");
            let end = src[at..]
                .find("async fn execute_python_background_tool(")
                .expect("execute_python_tool is still followed by the background tool");
            let body = &src[at..at + end];
            assert_eq!(
                body.matches("execute_staged_and_clean_up_on_failure(")
                    .count(),
                1
            );
            assert!(
                !body.contains(".execute_staged("),
                "the runtime was called directly"
            );
        }
    }
}
