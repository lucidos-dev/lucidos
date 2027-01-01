use super::super::LucidosEngine;
use super::bulk_limits::{bulk_threshold_error, BulkContext, MAX_BULK_BYTES, MAX_BULK_FILE_COUNT};
use crate::core::WriteAnnouncement;
use crate::engine::event_bus::{BusEvent, SystemEvent};
use crate::memory::MemorySource;
use chrono::Utc;
use std::path::{Path, PathBuf};
use std::time::Duration;

const GIT_CLONE_DESTINATION_REQUIRED: &str =
    "Error: destination is required and must start with one of two prefixes — \
     '.lucidos/tmp/<name>/' (ephemeral, gitignored, the default per best-practices \
     rule 8 for research / inspect / extract-then-discard work) or \
     'data/artifacts/imported/<name>/' (persistent, git-tracked — only when the \
     user has confirmed they want the full repo to live in the workspace). \
     Bare names without a prefix are rejected so a clone never silently lands \
     under data/artifacts/. For bulk reference corpora the user wants to keep \
     but not in the workspace, use `lucidos data-store add <name> <source-dir>` \
     to move into ~/.lucidos/data/<name>/.";

const GIT_CLONE_TIMEOUT: Duration = Duration::from_secs(600);

enum GitCloneRoute {
    Artifacts(String),
    Tmp(String),
}

#[allow(clippy::too_many_arguments)]
fn walk_dir(
    dir: &Path,
    base: &Path,
    dest_base: &str,
    include_patterns: &[String],
    exclude_patterns: &[String],
    default_excludes: &[&str],
    collected_files: &mut Vec<(String, String)>,
    imported_files: &mut Vec<String>,
    imported_count: &mut usize,
    skipped_count: &mut usize,
    total_bytes: &mut u64,
) -> Result<(), String> {
    if *imported_count > MAX_BULK_FILE_COUNT || *total_bytes > MAX_BULK_BYTES {
        return Ok(());
    }

    let entries = std::fs::read_dir(dir).map_err(|e| format!("Failed to read dir: {}", e))?;

    for entry in entries.filter_map(|e| e.ok()) {
        if *imported_count > MAX_BULK_FILE_COUNT || *total_bytes > MAX_BULK_BYTES {
            return Ok(());
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            *skipped_count += 1;
            continue;
        };
        if file_type.is_symlink() {
            *skipped_count += 1;
            continue;
        }
        let relative = path.strip_prefix(base).unwrap_or(&path);
        let relative_str = relative.to_string_lossy();

        if is_default_excluded(relative, default_excludes) {
            *skipped_count += 1;
            continue;
        }

        let is_excluded = !exclude_patterns.is_empty()
            && exclude_patterns
                .iter()
                .any(|pattern| glob::Pattern::new(pattern).is_ok_and(|p| p.matches(&relative_str)));

        if is_excluded {
            *skipped_count += 1;
            continue;
        }

        let is_included = include_patterns.is_empty()
            || include_patterns
                .iter()
                .any(|pattern| glob::Pattern::new(pattern).is_ok_and(|p| p.matches(&relative_str)));

        if !path.is_dir() && !is_included {
            *skipped_count += 1;
            continue;
        }

        if path.is_dir() {
            walk_dir(
                &path,
                base,
                dest_base,
                include_patterns,
                exclude_patterns,
                default_excludes,
                collected_files,
                imported_files,
                imported_count,
                skipped_count,
                total_bytes,
            )?;
        } else if path.is_file() {
            let extension = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let is_binary = crate::core::is_binary_extension(&extension);

            let dest_path = format!("{}/{}", dest_base, relative_str);

            if is_binary {
                *skipped_count += 1;
            } else {
                match std::fs::read_to_string(&path) {
                    Ok(content) => {
                        *total_bytes += content.len() as u64;
                        collected_files.push((dest_path, content));
                        imported_files.push(relative_str.to_string());
                        *imported_count += 1;
                    }
                    Err(_) => {
                        *skipped_count += 1;
                    }
                }
            }
        }
    }
    Ok(())
}

fn import_destination(destination: Option<&str>, filename: &str) -> String {
    let path = destination.map_or(filename, crate::core::artifact_relative_path);
    format!("imported/{}", path.trim_start_matches("imported/"))
}

#[easy_ext::ext(ImportExt)]
pub(crate) impl LucidosEngine {
    async fn execute_import_tool(
        &self,
        name: &str,
        args: &serde_json::Value,
        extraction_ctx: &str,
        thread_id: uuid::Uuid,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        match name {
            "import_file" => {
                let writer = crate::core::artifact_writer::ArtifactWriterOrigin::Thread(thread_id)
                    .resolve(self.event_bus.pool())
                    .await?;

                let source_path = args["source_path"].as_str().unwrap_or("");

                if source_path.is_empty() {
                    return Err("source_path is required".into());
                }

                let source = std::path::Path::new(source_path);
                let source = &std::path::absolute(source)?;
                crate::runtime::agent_sandbox::private_file_check(self.workspace_path())(source)?;

                if !source.exists() {
                    return Err(format!("File not found: {source_path}").into());
                }
                if !source.is_file() {
                    return Err(format!("Not a file: {source_path}").into());
                }

                if let Ok(meta) = source.metadata() {
                    if meta.len() > MAX_BULK_BYTES {
                        return Err(bulk_threshold_error(
                            BulkContext::ImportFile { source_path },
                            None,
                            meta.len(),
                        )
                        .into());
                    }
                }

                let filename = source
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("imported_file");

                let dest_arg = args.get("destination").and_then(|v| v.as_str());
                if let Some(d) = dest_arg {
                    if crate::core::is_path_traversal(d) {
                        return Err("destination must be relative with no '..' components".into());
                    }
                }
                let dest_relative = import_destination(dest_arg, filename);

                let held = self.lock_workspace_repo().await;
                let dest_relative = self
                    .artifact_manager
                    .resolve_collision_free_path(&dest_relative)?;

                let extension = source
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                let is_binary = crate::core::is_binary_extension(&extension);

                let (summary, _file_size, commit_sha) = if is_binary {
                    let bytes =
                        std::fs::read(source).map_err(|e| format!("Failed to read file: {e}"))?;
                    let size = bytes.len();
                    let main_commit = self
                        .artifact_manager
                        .write_and_commit(
                            &held,
                            &self.event_bus,
                            &dest_relative,
                            &bytes,
                            &format!("Import {}", dest_relative),
                            WriteAnnouncement::SupersededBy("ArtifactImported"),
                        )
                        .await?
                        .commit;

                    let summary = format!("{} file ({} bytes)", extension.to_uppercase(), size);
                    (Some(summary), size, main_commit)
                } else {
                    let content = match std::fs::read_to_string(source) {
                        Ok(c) => c,
                        Err(e) => {
                            let bytes = std::fs::read(source)
                                .map_err(|e| format!("Failed to read file: {e}"))?;
                            let size = bytes.len();
                            let summary = format!(
                                "Binary file ({} bytes) - could not read as text: {}",
                                size, e
                            );

                            let commit_sha = self
                                .artifact_manager
                                .write_and_commit(
                                    &held,
                                    &self.event_bus,
                                    &dest_relative,
                                    &bytes,
                                    &format!("Import {}", dest_relative),
                                    WriteAnnouncement::SupersededBy("ArtifactImported"),
                                )
                                .await?
                                .commit;
                            self.event_bus
                                .emit(BusEvent::System(SystemEvent::ArtifactImported {
                                    artifact_path: dest_relative.clone(),
                                    source_type: "local_file".into(),
                                    source_detail: source_path.into(),
                                    commit_hash: commit_sha.clone(),
                                    summary: Some(summary.clone()),
                                    writer_thread_id: Some(thread_id),
                                    writer: Some(writer.clone()),
                                }))
                                .await?;
                            let short_sha = &commit_sha[..commit_sha.floor_char_boundary(7)];
                            return Ok(format!("[ACTION COMPLETED] IMPORTED: artifacts/{} (binary, {} bytes, commit: {})", dest_relative, size, short_sha));
                        }
                    };
                    let size = content.len();
                    let main_commit = self
                        .artifact_manager
                        .write_and_commit(
                            &held,
                            &self.event_bus,
                            &dest_relative,
                            &content,
                            &format!("Import {}", dest_relative),
                            WriteAnnouncement::SupersededBy("ArtifactImported"),
                        )
                        .await?
                        .commit;
                    drop(held);

                    let summary = self
                        .summarize_artifact(&dest_relative, &content, thread_id)
                        .await;
                    (summary, size, main_commit)
                };

                self.event_bus
                    .emit(BusEvent::System(SystemEvent::ArtifactImported {
                        artifact_path: dest_relative.clone(),
                        source_type: "local_file".into(),
                        source_detail: source_path.into(),
                        commit_hash: commit_sha.clone(),
                        summary: summary.clone(),
                        writer_thread_id: Some(thread_id),
                        writer: Some(writer.clone()),
                    }))
                    .await?;

                let short_sha = &commit_sha[..commit_sha.floor_char_boundary(7)];
                Ok(format!(
                    "[ACTION COMPLETED] IMPORTED: artifacts/{} (from {}, commit: {})",
                    dest_relative, source_path, short_sha
                ))
            }
            "git_clone" => {
                let url = args["url"].as_str().unwrap_or("");
                if url.is_empty() {
                    return Err("url is required".into());
                }

                let shown_url = crate::core::git_auth::redacted(url);
                let repo_name = shown_url
                    .trim_end_matches(".git")
                    .rsplit('/')
                    .next()
                    .unwrap_or("repo");

                let branch = args
                    .get("branch")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());

                let raw_destination = match args.get("destination").and_then(|v| v.as_str()) {
                    Some(d) if !d.trim().is_empty() => d.trim(),
                    _ => return Err(GIT_CLONE_DESTINATION_REQUIRED.into()),
                };

                if crate::core::is_path_traversal(raw_destination) {
                    return Err("destination must be relative with no '..' components".into());
                }

                let dest_route = if let Some(sub) = raw_destination
                    .strip_prefix(crate::core::TMP_DIR)
                    .and_then(|rest| rest.strip_prefix('/'))
                {
                    GitCloneRoute::Tmp(sub.trim_matches('/').to_string())
                } else if let Some(sub) = raw_destination
                    .strip_prefix("data/artifacts/imported/")
                    .or_else(|| raw_destination.strip_prefix("artifacts/imported/"))
                    .or_else(|| raw_destination.strip_prefix("imported/"))
                {
                    GitCloneRoute::Artifacts(sub.trim_matches('/').to_string())
                } else {
                    return Err(GIT_CLONE_DESTINATION_REQUIRED.into());
                };

                if matches!(&dest_route, GitCloneRoute::Tmp(s) | GitCloneRoute::Artifacts(s) if s.is_empty())
                {
                    return Err(
                        "destination must include a subdirectory name (got just a prefix)".into(),
                    );
                }

                let include_patterns: Vec<String> = args
                    .get("include_patterns")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();

                let exclude_patterns: Vec<String> = args
                    .get("exclude_patterns")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();

                let access = crate::core::git_auth::CloneAccess::resolve(&self.pool, &[url]).await;

                let dest_subdir = match dest_route {
                    GitCloneRoute::Tmp(sub) => {
                        let (data_path, target) =
                            self.resolve_data_path(&format!("{}/{sub}", crate::core::TMP_DIR))?;
                        crate::core::data_access::check_data_write(self.workspace_path(), &target)?;
                        target.create_parent_dirs().map_err(|e| {
                            format!("Failed to create the folder for {data_path}: {e}")
                        })?;
                        let target = target.real();
                        if target.exists() {
                            return Err(destination_taken(&format!(".lucidos/tmp/{sub}")).into());
                        }
                        log_legacy!(@git_clone, "Cloning {} to {:?} (.lucidos/tmp/)", shown_url, target);
                        crate::core::git_auth::shallow_clone_within(
                            self.workspace_path(),
                            url,
                            branch.as_deref(),
                            target,
                            &access,
                            GIT_CLONE_TIMEOUT,
                        )
                        .await?;
                        return Ok(format!(
                            "[ACTION COMPLETED] CLONED TO TMP: {} → .lucidos/tmp/{}/ (ephemeral, gitignored, not indexed). \
                             Extract any files the app actually needs into data/artifacts/imported/<name>/ via copy_file or import_file.",
                            shown_url, sub
                        ));
                    }
                    GitCloneRoute::Artifacts(sub) => sub,
                };

                let dest_base = format!("imported/{}", dest_subdir);
                refuse_taken_destination(self.workspace_path(), &dest_base)?;

                let scratch = tempfile::Builder::new()
                    .prefix("lucidos-clone-")
                    .tempdir()
                    .map_err(|e| format!("Cannot create a clone directory: {e}"))?;
                let temp_dir = scratch.path().join("repo");
                log_legacy!(@git_clone, "Cloning {} to {:?}", shown_url, temp_dir);

                crate::core::git_auth::shallow_clone_within(
                    self.workspace_path(),
                    url,
                    branch.as_deref(),
                    &temp_dir,
                    &access,
                    GIT_CLONE_TIMEOUT,
                )
                .await?;

                let default_excludes = [
                    "**/.git/**",
                    "**/node_modules/**",
                    "**/__pycache__/**",
                    "*.pyc",
                    "**/.DS_Store",
                    "target/**",
                    "*.lock",
                    "dist/**",
                    "build/**",
                    "**/.next/**",
                    "vendor/**",
                ];

                let mut imported_count = 0;
                let mut skipped_count = 0;
                let mut imported_files: Vec<String> = Vec::new();

                let mut collected_files: Vec<(String, String)> = Vec::new();
                let mut total_bytes: u64 = 0;
                walk_dir(
                    &temp_dir,
                    &temp_dir,
                    &dest_base,
                    &include_patterns,
                    &exclude_patterns,
                    &default_excludes,
                    &mut collected_files,
                    &mut imported_files,
                    &mut imported_count,
                    &mut skipped_count,
                    &mut total_bytes,
                )?;
                let env_note = env_files_note(&skipped_env_files(&temp_dir, &default_excludes)?);
                drop(scratch);

                if imported_count == 0 {
                    return Ok(format!(
                        "No files imported from {}. {} files skipped due to filters.{}",
                        shown_url, skipped_count, env_note
                    ));
                }

                if imported_count > MAX_BULK_FILE_COUNT || total_bytes > MAX_BULK_BYTES {
                    return Err(bulk_threshold_error(
                        BulkContext::Clone { url: &shown_url },
                        Some(imported_count),
                        total_bytes,
                    )
                    .into());
                }

                let commit_msg = format!("Import {} files from {}", imported_count, shown_url);
                let held = self.lock_workspace_repo().await;
                refuse_taken_destination(self.workspace_path(), &dest_base)?;
                let commit_sha = self
                    .artifact_manager
                    .write_batch_and_commit(&held, &collected_files, &commit_msg)
                    .await?;
                drop(held);

                self.event_bus
                    .emit(BusEvent::System(SystemEvent::RepositoryImported {
                        url: shown_url.clone(),
                        branch: branch.unwrap_or_default(),
                        destination: dest_base.clone(),
                        file_count: imported_count,
                        skipped_count,
                        commit: commit_sha.clone(),
                        files: imported_files.iter().take(100).cloned().collect(),
                    }))
                    .await?;

                let summary = format!(
                    "Repository {} cloned: {} files imported to artifacts/{}",
                    repo_name, imported_count, dest_base
                );
                self.index_memory(
                    MemorySource::Artifact {
                        path: dest_base.clone(),
                        commit: commit_sha.clone(),
                    },
                    &summary,
                    Utc::now(),
                    Some(extraction_ctx),
                )
                .await;

                log_legacy!(@git_clone, "Imported {} files, skipped {}", imported_count, skipped_count);
                Ok(format!(
                    "[ACTION COMPLETED] CLONED REPOSITORY: {} files imported to artifacts/{} (skipped {} binary/excluded files, commit: {}).{}",
                    imported_count, dest_base, skipped_count, &commit_sha[..commit_sha.floor_char_boundary(7)], env_note
                ))
            }
            _ => Err(format!("Unknown import tool: {}", name).into()),
        }
    }

    async fn import_file_from_path(
        &self,
        source: &std::path::Path,
        dest_relative: &str,
        writer: crate::engine::event_bus::ArtifactWriter,
    ) -> Result<(String, String, String), Box<dyn std::error::Error + Send + Sync>> {
        if !source.exists() {
            return Err(format!("File not found: {:?}", source).into());
        }
        if !source.is_file() {
            return Err(format!("Not a file: {:?}", source).into());
        }

        let held = self.lock_workspace_repo().await;
        let dest_relative = self
            .artifact_manager
            .resolve_collision_free_path(dest_relative)?;

        let extension = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        let is_binary = crate::core::is_binary_extension(&extension);

        let commit_sha = if is_binary {
            let bytes = std::fs::read(source)?;
            self.artifact_manager
                .write_and_commit(
                    &held,
                    &self.event_bus,
                    &dest_relative,
                    &bytes,
                    &format!("Import {}", dest_relative),
                    WriteAnnouncement::SupersededBy("ArtifactImported"),
                )
                .await?
                .commit
        } else {
            let content = std::fs::read_to_string(source)?;
            self.artifact_manager
                .write_and_commit(
                    &held,
                    &self.event_bus,
                    &dest_relative,
                    &content,
                    &format!("Import {}", dest_relative),
                    WriteAnnouncement::SupersededBy("ArtifactImported"),
                )
                .await?
                .commit
        };
        drop(held);
        log_legacy!(@import, "Committed: {}", &commit_sha[..commit_sha.floor_char_boundary(7)]);

        self.event_bus
            .emit(BusEvent::System(SystemEvent::ArtifactImported {
                artifact_path: dest_relative.clone(),
                source_type: "local_file".into(),
                source_detail: source.to_string_lossy().to_string(),
                commit_hash: commit_sha.clone(),
                summary: None,
                writer_thread_id: None,
                writer: Some(writer),
            }))
            .await?;

        let msg = format!(
            "[ACTION COMPLETED] IMPORTED: artifacts/{} (commit: {})",
            dest_relative,
            &commit_sha[..commit_sha.floor_char_boundary(7)]
        );
        Ok((msg, commit_sha, dest_relative))
    }
}

const ENV_TEMPLATE_SUFFIXES: &[&str] = &[".example", ".sample", ".template", ".dist"];

/// The most skipped env files a clone's reply lists by name.
const NAMED_ENV_FILES: usize = 20;

/// True for `.env` and variants such as `.env.local`, but not for templates.
fn is_env_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    name == ".env"
        || (name.starts_with(".env.") && !ENV_TEMPLATE_SUFFIXES.iter().any(|s| name.ends_with(s)))
}

/// A `*.ext` pattern and a pattern that starts with `**/` match at every folder
/// level. Any other pattern matches only at the top of the repository.
fn is_default_excluded(relative: &Path, default_excludes: &[&str]) -> bool {
    is_env_file(relative)
        || default_excludes.iter().any(|pattern| {
            if let Some(ext) = pattern.strip_prefix("*.") {
                return relative
                    .extension()
                    .is_some_and(|e| e.to_string_lossy() == ext);
            }
            let name = pattern.trim_end_matches("/**");
            match name.strip_prefix("**/") {
                Some(name) => relative.file_name().is_some_and(|f| f == name),
                None => relative.starts_with(name),
            }
        })
}

/// The env files a clone leaves out, for its reply. Folders that are skipped
/// whole are not searched.
fn skipped_env_files(root: &Path, default_excludes: &[&str]) -> std::io::Result<Vec<String>> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let file_type = entry.file_type()?;
            if is_env_file(relative) {
                if !file_type.is_symlink() {
                    found.push(relative.to_string_lossy().into_owned());
                }
            } else if file_type.is_dir() && !is_default_excluded(relative, default_excludes) {
                folders.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

fn env_files_note(env_files: &[String]) -> String {
    if env_files.is_empty() {
        return String::new();
    }
    let named = env_files[..env_files.len().min(NAMED_ENV_FILES)].join(", ");
    let more = match env_files.len().saturating_sub(NAMED_ENV_FILES) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!(
        " Env files were left out because they can hold secrets: {named}{more}. Tell the user which."
    )
}

fn destination_taken(shown: &str) -> String {
    format!("Destination already exists: {shown}. Delete it first or pick a different name.")
}

/// INVARIANT: A dangling link at `artifact_path` counts as taken, because a
/// write there would follow it.
fn refuse_taken_destination(workspace: &Path, artifact_path: &str) -> Result<(), String> {
    let shown = format!("artifacts/{artifact_path}");
    let destination = workspace
        .join(crate::core::ARTIFACTS_DIR)
        .join(artifact_path);
    // Drops a final `/.`, which would make the check follow a link.
    let destination: PathBuf = destination.components().collect();
    match std::fs::symlink_metadata(destination) {
        Ok(_) => Err(destination_taken(&shown)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Cannot check the destination {shown}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_import_destination_lands_in_imported_once() {
        for given in [
            "report.pdf",
            "imported/report.pdf",
            "artifacts/imported/report.pdf",
            "artifacts/report.pdf",
        ] {
            assert_eq!(
                import_destination(Some(given), "x.pdf"),
                "imported/report.pdf",
                "{given}"
            );
        }
        assert_eq!(import_destination(None, "x.pdf"), "imported/x.pdf");
    }

    #[test]
    fn git_clone_hands_the_raw_url_only_to_the_clone() {
        let src = include_str!("import.rs");
        let start = src.find("let shown_url =").expect("the git_clone arm");
        let arm = &src[start..src[start..].find("Unknown import tool").unwrap() + start];
        let names_raw_url = |line: &str| {
            line.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|token| token == "url")
        };
        let allowed = [
            "CloneAccess::resolve(&self.pool, &[url])",
            "git_auth::redacted(url)",
            "url: shown_url",
            "url: &shown_url",
        ];
        for line in arm.lines().filter(|l| names_raw_url(l)) {
            let trimmed = line.trim();
            assert!(
                trimmed == "url," || allowed.iter().any(|a| trimmed.contains(a)),
                "git_clone passes the raw URL somewhere other than the clone: {trimmed}"
            );
        }
        assert_eq!(
            arm.lines().filter(|l| l.trim() == "url,").count(),
            2,
            "the two shallow_clone_within calls are the only raw-URL arguments"
        );
    }

    fn source_repository() -> tempfile::TempDir {
        let source = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(source.path()).unwrap();
        std::fs::write(source.path().join("notes.md"), "from the repository").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("notes.md")).unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let author = git2::Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &author, &author, "add notes", &tree, &[])
            .unwrap();
        source
    }

    async fn clone_into(engine: &LucidosEngine, source: &Path) -> Result<String, String> {
        let args = serde_json::json!({
            "url": format!("file://{}", source.display()),
            "destination": "data/artifacts/imported/demo",
        });
        engine
            .execute_import_tool("git_clone", &args, "", uuid::Uuid::new_v4())
            .await
            .map_err(|e| e.to_string())
    }

    #[tokio::test]
    async fn a_second_clone_never_writes_into_the_first() {
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };
        if !in_engine_child(
            "engine::tools::import::tests::a_second_clone_never_writes_into_the_first",
        )
        .await
        {
            return;
        }
        let source = source_repository();
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let folder = engine.workspace_path().join("data/artifacts/imported/demo");

        clone_into(&engine, source.path()).await.unwrap();
        std::fs::write(folder.join("notes.md"), "my edit").unwrap();
        let refused = clone_into(&engine, source.path()).await.unwrap_err();

        assert!(refused.contains("already exists"), "{refused}");
        assert!(refused.contains("artifacts/imported/demo"), "{refused}");
        let kept = std::fs::read_to_string(folder.join("notes.md")).unwrap();
        assert_eq!(kept, "my edit");

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    fn commit_files(root: &Path, files: &[&str]) {
        let repo = git2::Repository::open(root).unwrap();
        let mut index = repo.index().unwrap();
        for file in files {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
            index.add_path(Path::new(file)).unwrap();
        }
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let author = git2::Signature::now("Test", "test@example.com").unwrap();
        let parent = repo.head().unwrap().peel_to_commit().unwrap();
        repo.commit(
            Some("HEAD"),
            &author,
            &author,
            "add files",
            &tree,
            &[&parent],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn a_clone_never_commits_nested_env_files_or_dependency_folders() {
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };
        if !in_engine_child(
            "engine::tools::import::tests::a_clone_never_commits_nested_env_files_or_dependency_folders",
        )
        .await
        {
            return;
        }
        let kept = [
            ".env.example",
            "guide/environment.md",
            "notes.md",
            "services/api/.env.local.sample",
            "services/api/.env.template",
            "services/api/main.py",
            "src/build/plan.rs",
            "src/dist/mod.rs",
            "src/target/mod.rs",
            "src/vendor/mod.rs",
        ];
        let skipped = [
            ".env",
            ".env.production",
            "build/out.txt",
            "services/api/.env",
            "services/api/.env.local",
            "web/.DS_Store",
            "web/.next/page.js",
            "web/__pycache__/a.txt",
            "web/node_modules/pkg/index.js",
        ];
        let source = source_repository();
        commit_files(source.path(), &[&kept[..], &skipped[..]].concat());
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;

        let reply = clone_into(&engine, source.path()).await.unwrap();
        assert!(
            reply.contains(
                ": .env, .env.production, services/api/.env, services/api/.env.local. Tell"
            ),
            "{reply}"
        );

        let repo = git2::Repository::open(engine.workspace_path()).unwrap();
        let commit = repo.head().unwrap().peel_to_commit().unwrap();
        let mut committed = Vec::new();
        commit
            .tree()
            .unwrap()
            .walk(git2::TreeWalkMode::PreOrder, |folder, entry| {
                let path = format!("{folder}{}", entry.name().unwrap());
                if let Some(file) = path.strip_prefix("data/artifacts/imported/demo/") {
                    if entry.kind() == Some(git2::ObjectType::Blob) {
                        committed.push(file.to_string());
                    }
                }
                git2::TreeWalkResult::Ok
            })
            .unwrap();
        committed.sort();
        assert_eq!(committed, kept);

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn git_clone_refuses_a_repository_that_reaches_into_a_private_folder() {
        use crate::core::git::test_support::PrivateRepos;
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };
        if !in_engine_child(
            "engine::tools::import::tests::git_clone_refuses_a_repository_that_reaches_into_a_private_folder",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let repos = PrivateRepos::new(engine.workspace_path()).await;

        for (shape, repo) in &repos.reaching {
            for url in [
                format!("file://{}", repo.display()),
                format!("FILE://localhost{}", repo.display()),
                repo.display().to_string(),
            ] {
                let args = serde_json::json!({ "url": url, "destination": ".lucidos/tmp/demo" });
                let told = engine
                    .execute_import_tool("git_clone", &args, "", uuid::Uuid::new_v4())
                    .await
                    .map_err(|e| e.to_string());
                let landed = engine.workspace_path().join(".lucidos/tmp/demo");
                assert!(!landed.exists(), "{shape}: {told:?}");
                let refused = told.unwrap_err();
                assert!(
                    refused.contains("in a private folder"),
                    "{shape}: {refused}"
                );
            }
        }
        let direct = clone_into(&engine, &repos.private.join("diary")).await;
        assert!(direct.unwrap_err().contains("in a private folder"));
        clone_into(&engine, &repos.open).await.unwrap();

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    #[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
    async fn confined_clone_serves_both_git_clone_destinations() {
        use crate::core::git::test_support::{enforced_for, PrivateRepos};
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };
        if !in_engine_child(
            "engine::tools::import::tests::confined_clone_serves_both_git_clone_destinations",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let repos = PrivateRepos::new(engine.workspace_path()).await;
        let sandbox = enforced_for(engine.workspace_path());
        for (destination, landed) in [
            (".lucidos/tmp/demo", ".lucidos/tmp/demo/manifest.toml"),
            (
                "data/artifacts/imported/demo",
                "data/artifacts/imported/demo/manifest.toml",
            ),
        ] {
            let sandbox = sandbox.clone();
            let args = serde_json::json!({
                "url": format!("file://{}", repos.open.display()),
                "destination": destination,
            });
            // Only the clone itself is confined: the import's own commit is not.
            let clone = crate::core::git::with_git_sandbox(
                move |args| match args {
                    [] => Ok(sandbox.clone()),
                    _ => Ok(crate::core::agent_sandbox::Sandbox::unsandboxed()),
                },
                engine.execute_import_tool("git_clone", &args, "", uuid::Uuid::new_v4()),
            );
            clone.await.unwrap();
            assert!(engine.workspace_path().join(landed).is_file());
        }

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_clone_refuses_a_folder_that_appears_while_it_runs() {
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };
        if !in_engine_child(
            "engine::tools::import::tests::a_clone_refuses_a_folder_that_appears_while_it_runs",
        )
        .await
        {
            return;
        }
        let source = source_repository();
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let folder = engine.workspace_path().join("data/artifacts/imported/demo");

        let held = engine.lock_workspace_repo().await;
        let mut clone = std::pin::pin!(clone_into(&engine, source.path()));
        let waiting = tokio::time::timeout(Duration::from_secs(1), &mut clone).await;
        assert!(waiting.is_err(), "the clone never waited for the lock");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("notes.md"), "mine").unwrap();
        drop(held);
        let refused = clone.await.unwrap_err();

        assert!(refused.contains("already exists"), "{refused}");
        let kept = std::fs::read_to_string(folder.join("notes.md")).unwrap();
        assert_eq!(kept, "mine");

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[test]
    fn a_dangling_link_counts_as_a_taken_clone_destination() {
        let ws = tempfile::tempdir().unwrap();
        let imported = ws.path().join("data/artifacts/imported");
        std::fs::create_dir_all(&imported).unwrap();
        std::os::unix::fs::symlink("gone", imported.join("demo")).unwrap();

        for taken in ["imported/demo", "imported/demo/."] {
            assert!(refuse_taken_destination(ws.path(), taken).is_err());
        }
        refuse_taken_destination(ws.path(), "imported/other").unwrap();
    }

    fn walk(root: &Path, include: &[String], exclude: &[String]) -> (Vec<String>, usize) {
        let mut collected = Vec::new();
        let mut imported_files = Vec::new();
        let (mut imported, mut skipped, mut bytes) = (0usize, 0usize, 0u64);
        walk_dir(
            root,
            root,
            "imported/x",
            include,
            exclude,
            &[],
            &mut collected,
            &mut imported_files,
            &mut imported,
            &mut skipped,
            &mut bytes,
        )
        .expect("walk");
        imported_files.sort();
        (imported_files, skipped)
    }

    #[test]
    fn a_dir_default_exclude_skips_only_that_directory() {
        let d = tempfile::tempdir().unwrap();
        for dir in [".git", ".github/workflows", "build"] {
            std::fs::create_dir_all(d.path().join(dir)).unwrap();
        }
        for file in [".git/HEAD", ".github/workflows/ci.yml", ".gitignore"] {
            std::fs::write(d.path().join(file), "x").unwrap();
        }
        std::fs::write(d.path().join("build/out.txt"), "x").unwrap();
        std::fs::write(d.path().join("build.rs"), "fn main() {}").unwrap();

        let (mut imported, mut skipped, mut bytes) = (0usize, 0usize, 0u64);
        let (mut collected, mut files) = (Vec::new(), Vec::new());
        walk_dir(
            d.path(),
            d.path(),
            "imported/x",
            &[],
            &[],
            &[".git/**", "build/**"],
            &mut collected,
            &mut files,
            &mut imported,
            &mut skipped,
            &mut bytes,
        )
        .expect("walk");
        files.sort();
        assert_eq!(
            files,
            vec![".github/workflows/ci.yml", ".gitignore", "build.rs"]
        );
        assert_eq!(skipped, 2, "only .git/ and build/ are skipped");
    }

    #[test]
    fn env_variants_are_env_files_and_templates_are_not() {
        for name in [".env", "a/b/.env", ".env.local", ".ENV", ".env.example.bak"] {
            assert!(is_env_file(Path::new(name)), "{name}");
        }
        for suffix in ENV_TEMPLATE_SUFFIXES {
            let name = format!("a/.env{suffix}");
            assert!(!is_env_file(Path::new(&name)), "{name}");
        }
        for name in ["environment.md", ".envrc", "prod.env", ".env/README.md"] {
            assert!(!is_env_file(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn a_long_list_of_skipped_env_files_is_cut_with_a_count() {
        let files = vec![".env".to_string(); NAMED_ENV_FILES + 2];
        assert!(env_files_note(&files).contains(".env and 2 more."));
        assert_eq!(env_files_note(&[]), "");
    }

    fn tree() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src/deep")).unwrap();
        std::fs::create_dir_all(d.path().join("vendor")).unwrap();
        std::fs::write(d.path().join("top.py"), "print(1)").unwrap();
        std::fs::write(d.path().join("src/a.rs"), "fn a() {}").unwrap();
        std::fs::write(d.path().join("src/deep/b.rs"), "fn b() {}").unwrap();
        std::fs::write(d.path().join("vendor/v.rs"), "fn v() {}").unwrap();
        d
    }

    #[test]
    fn include_patterns_select_files_without_pruning_the_directories_holding_them() {
        let d = tree();
        let include = vec!["*.py".to_string(), "src/**/*.rs".to_string()];
        let (files, _) = walk(d.path(), &include, &[]);
        assert_eq!(
            files,
            vec![
                "src/a.rs".to_string(),
                "src/deep/b.rs".to_string(),
                "top.py".to_string()
            ],
            "an include list must reach files nested under directories that match no file glob"
        );
    }

    #[test]
    fn exclude_patterns_still_prune_a_subtree() {
        let d = tree();
        let (files, _) = walk(d.path(), &[], &["vendor/**".to_string()]);
        assert!(
            !files.iter().any(|f| f.starts_with("vendor/")),
            "got {files:?}"
        );
        assert!(files.contains(&"src/a.rs".to_string()), "got {files:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_in_a_cloned_tree_is_skipped_not_followed() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "host file").unwrap();
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("real.txt"), "kept").unwrap();
        std::os::unix::fs::symlink(outside.path(), d.path().join("link")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            d.path().join("file_link"),
        )
        .unwrap();

        let (files, skipped) = walk(d.path(), &[], &[]);
        assert_eq!(files, vec!["real.txt".to_string()]);
        assert_eq!(skipped, 2, "both links are skipped");
    }

    #[tokio::test]
    async fn import_file_from_path_resolves_its_destination_under_the_repo_lock() {
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };

        if !in_engine_child(
            "engine::tools::import::tests::import_file_from_path_resolves_its_destination_under_the_repo_lock",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let source_dir = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("c.txt");
        std::fs::write(&source, "incoming").unwrap();

        let held = engine.lock_workspace_repo().await;
        let importer = engine.clone();
        let task = tokio::spawn(async move {
            importer
                .import_file_from_path(
                    &source,
                    "imported/c.txt",
                    crate::engine::event_bus::ArtifactWriter::Person,
                )
                .await
                .map_err(|e| e.to_string())
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let taken = engine
            .workspace_path()
            .join(crate::core::ARTIFACTS_DIR)
            .join("imported/c.txt");
        std::fs::create_dir_all(taken.parent().unwrap()).unwrap();
        std::fs::write(&taken, "someone else").unwrap();
        drop(held);

        let (_, _, resolved) = task.await.unwrap().expect("the import succeeds");
        assert_ne!(
            resolved, "imported/c.txt",
            "the import took a name already in use"
        );
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "someone else");

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn the_import_file_tool_resolves_its_destination_under_the_repo_lock() {
        use crate::test_support::{
            boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db,
        };

        if !in_engine_child(
            "engine::tools::import::tests::the_import_file_tool_resolves_its_destination_under_the_repo_lock",
        )
        .await
        {
            return;
        }
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let source_dir = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("d.png");
        std::fs::write(&source, [0x89, b'P', b'N', b'G']).unwrap();

        let held = engine.lock_workspace_repo().await;
        let importer = engine.clone();
        let args = serde_json::json!({
            "source_path": source.to_string_lossy(),
            "destination": "imported/d.png",
        });
        let task = tokio::spawn(async move {
            importer
                .execute_import_tool("import_file", &args, "", uuid::Uuid::new_v4())
                .await
                .map_err(|e| e.to_string())
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let taken = engine
            .workspace_path()
            .join(crate::core::ARTIFACTS_DIR)
            .join("imported/d.png");
        std::fs::create_dir_all(taken.parent().unwrap()).unwrap();
        std::fs::write(&taken, "someone else").unwrap();
        drop(held);

        let reply = task.await.unwrap().expect("the import succeeds");
        assert!(reply.contains("d (1).png"), "{reply}");
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "someone else");

        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[test]
    fn an_empty_include_list_imports_the_whole_tree() {
        let d = tree();
        let (files, _) = walk(d.path(), &[], &[]);
        assert_eq!(files.len(), 4, "got {files:?}");
    }
}
