//! An agent can swap a file for a link. So the engine opens, writes or deletes
//! such a file through a *pinned path*. Any other call is listed with its reason.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::test_support::source_scan::is_test_path;

/// Whole crates whose code touches files that agents can write.
const CRATES: [&str; 3] = ["lucidos-api", "lucidos-content", "lucidos-tools"];

const SINGLE_FILES: [&str; 11] = [
    "lucidos-agent-session/src/engine/agent_session/run_session/spawn_context.rs",
    "lucidos-api-proxy/src/api/proxy.rs",
    "lucidos-api-proxy/src/api/proxy_migration.rs",
    "lucidos-core/src/engine/git_ops/exclude.rs",
    "lucidos-core/src/engine/git_ops/guarded.rs",
    "lucidos-core/src/engine/worktree_files.rs",
    "lucidos-core/src/engine/worktree_provision.rs",
    "lucidos-core/src/ports/scheduler/triggers/definition.rs",
    "lucidos-engine/src/engine/user_profile.rs",
    "lucidos-runtime/src/runtime/python.rs",
    "lucidos-store/src/core/worktree_pin.rs",
];

/// These calls read or change no file's contents. They answer about a name.
const NAME_ONLY: [&str; 6] = [
    "canonicalize",
    "exists",
    "metadata",
    "read_dir",
    "symlink_metadata",
    "try_exists",
];

/// File, function, call, and how often the function makes it.
type Site = (&'static str, &'static str, &'static str, usize);

struct Exception {
    why: &'static str,
    sites: &'static [Site],
}

const EXCEPTIONS: &[Exception] = &[
    Exception {
        why: "Plugin installs, updates and removals are converted in a change of their own.",
        sites: &[
            ("lucidos-api/src/api/plugins.rs", "prune_uploads_older_than", "fs::remove_dir_all", 1),
            ("lucidos-api/src/api/plugins.rs", "upload_archive", "fs::create_dir_all", 1),
            ("lucidos-api/src/api/plugins.rs", "upload_archive", "fs::remove_dir_all", 1),
            ("lucidos-api/src/api/plugins.rs", "upload_archive", "fs::write", 1),
            ("lucidos-content/src/core/plugin_catalog_cache.rs", "load", "fs::read_to_string", 1),
            ("lucidos-content/src/core/plugin_marketplaces.rs", "clone_marketplace", "fs::create_dir_all", 1),
            ("lucidos-content/src/core/plugin_marketplaces.rs", "clone_marketplace", "fs::remove_dir_all", 1),
            ("lucidos-content/src/core/plugin_marketplaces.rs", "load_registry", "fs::read_to_string", 1),
            ("lucidos-content/src/core/plugin_marketplaces.rs", "save_registry", "fs::create_dir_all", 1),
            ("lucidos-content/src/core/plugin_marketplaces.rs", "save_registry", "fs::write", 1),
            ("lucidos-content/src/core/plugin_media.rs", "prune_cache", "fs::remove_dir", 1),
            ("lucidos-content/src/core/plugin_media.rs", "remove_copy", "fs::remove_dir_all", 1),
            ("lucidos-content/src/core/plugin_media.rs", "sha256_of", "File::open", 1),
            ("lucidos-content/src/core/plugin_media.rs", "single_app_icon", "fs::read_to_string", 1),
            ("lucidos-content/src/core/plugin_media.rs", "write_copy", "fs::copy", 1),
            ("lucidos-content/src/core/plugin_media.rs", "write_copy", "fs::create_dir_all", 2),
            ("lucidos-content/src/core/plugin_media.rs", "write_copy", "fs::rename", 1),
            ("lucidos-content/src/core/plugin_media.rs", "write_copy", "fs::write", 1),
            ("lucidos-content/src/core/plugins.rs", "read_manifest", "fs::read_to_string", 1),
            ("lucidos-content/src/core/plugins.rs", "validate_themes", "fs::read", 1),
            ("lucidos-content/src/core/plugins.rs", "validate_widgets", "fs::read_to_string", 1),
            ("lucidos-tools/src/engine/tools/plugins/merge.rs", "plan_dropped_triggers", "fs::read", 1),
            ("lucidos-tools/src/engine/tools/plugins/merge.rs", "plan_shipped_triggers", "fs::read", 1),
            ("lucidos-tools/src/engine/tools/plugins/merge.rs", "plan_shipped_triggers", "fs::read_to_string", 1),
            ("lucidos-tools/src/engine/tools/plugins/merge.rs", "read_mergeable", "fs::read", 1),
            ("lucidos-tools/src/engine/tools/plugins/merge.rs", "save", "fs::remove_file", 1),
            ("lucidos-tools/src/engine/tools/plugins/mod.rs", "install_from_unpacked_with_bus", "fs::read", 1),
            ("lucidos-tools/src/engine/tools/plugins/mod.rs", "prune_empty_parents", "fs::remove_dir", 1),
            ("lucidos-tools/src/engine/tools/plugins/mod.rs", "remove_dropped_files", "fs::remove_file", 1),
            ("lucidos-tools/src/engine/tools/plugins/mod.rs", "resync_plugin_triggers", "fs::read_to_string", 1),
            ("lucidos-tools/src/engine/tools/plugins/mod.rs", "uninstall_with_bus", "fs::remove_file", 1),
            ("lucidos-tools/src/engine/tools/plugins/mod.rs", "validate_plugin_triggers_event_driven", "fs::read_to_string", 1),
            ("lucidos-tools/src/engine/tools/plugins/registry.rs", "disk_matches_tree", "fs::read_link", 1),
            ("lucidos-tools/src/engine/tools/plugins/registry.rs", "modified_triggers", "fs::read", 1),
            ("lucidos-tools/src/engine/tools/plugins/source.rs", "copy_atomic", "fs::copy", 1),
            ("lucidos-tools/src/engine/tools/plugins/source.rs", "extract_zip", "File::create", 1),
            ("lucidos-tools/src/engine/tools/plugins/source.rs", "extract_zip", "File::open", 1),
            ("lucidos-tools/src/engine/tools/plugins/source.rs", "extract_zip", "fs::create_dir_all", 2),
            ("lucidos-tools/src/engine/tools/plugins/source.rs", "fetch_source", "fs::create_dir_all", 2),
            ("lucidos-tools/src/engine/tools/plugins/source.rs", "fetch_source", "fs::remove_dir_all", 1),
            ("lucidos-tools/src/engine/tools/plugins/source.rs", "write_atomic", "fs::write", 1),
            ("lucidos-tools/src/engine/tools/plugins/source.rs", "write_atomic_like", "fs::set_permissions", 1),
            ("lucidos-tools/src/engine/tools/plugins/source.rs", "write_atomic_like", "fs::write", 1),
            ("lucidos-tools/src/engine/tools/plugins/source.rs", "write_via_tmp", "fs::create_dir_all", 1),
            ("lucidos-tools/src/engine/tools/plugins/source.rs", "write_via_tmp", "fs::rename", 1),
        ],
    },
    Exception {
        why: "`git clone` writes by name itself, so its result is moved by name too.",
        sites: &[
            ("lucidos-content/src/core/git_auth.rs", "shallow_clone_within", "fs::remove_dir_all", 1),
            ("lucidos-content/src/core/git_auth.rs", "shallow_clone_within", "fs::rename", 1),
        ],
    },
    Exception {
        why: "The import tool reads a full host path that was named to it.",
        sites: &[
            ("lucidos-tools/src/engine/tools/import.rs", "execute_import_tool", "fs::read", 2),
            ("lucidos-tools/src/engine/tools/import.rs", "execute_import_tool", "fs::read_to_string", 1),
            ("lucidos-tools/src/engine/tools/import.rs", "import_file_from_path", "fs::read", 1),
            ("lucidos-tools/src/engine/tools/import.rs", "import_file_from_path", "fs::read_to_string", 1),
            ("lucidos-tools/src/engine/tools/import.rs", "walk_dir", "fs::read_to_string", 1),
        ],
    },
    Exception {
        why: "A new temporary folder with a random name, shared with code that opens by name.",
        sites: &[
            ("lucidos-api/src/api/artifacts.rs", "upload_file", "fs::write", 1),
            ("lucidos-content/src/core/image_decode.rs", "convert_image", "File::open", 1),
            ("lucidos-content/src/core/image_decode.rs", "convert_image", "fs::write", 1),
        ],
    },
    Exception {
        why: "`.lucidos/` itself is read-only to agents.",
        sites: &[
            ("lucidos-api/src/api/engine_socket.rs", "serve_checked", "fs::remove_file", 1),
            ("lucidos-core/src/engine/worktree_provision.rs", "new_staging_folder", "fs::create_dir_all", 1),
            ("lucidos-core/src/engine/worktree_provision.rs", "new_staging_folder", "fs::remove_dir_all", 1),
        ],
    },
    Exception {
        why: "Files that ship with Lucidos, outside every workspace.",
        sites: &[
            ("lucidos-api/src/api/mod.rs", "serve_frontend", "ServeDir::new", 1),
            ("lucidos-api/src/api/mod.rs", "serve_shell", "fs::read_to_string", 1),
            ("lucidos-api/src/api/sdk.rs", "read_beside", "fs::read_to_string", 1),
            ("lucidos-api/src/api/sdk.rs", "read_sdk_file", "fs::read_to_string", 2),
            ("lucidos-content/src/core/oauth_registry.rs", "load_providers", "fs::read_to_string", 1),
        ],
    },
    Exception {
        why: "Only a hash or a yes/no leaves, never the file's text.",
        sites: &[
            ("lucidos-api/src/api/handshake_scripts.rs", "approve_handshake_script", "fs::read", 1),
            ("lucidos-api/src/api/handshake_scripts.rs", "list_handshake_scripts", "fs::read", 1),
            ("lucidos-tools/src/engine/tools/files.rs", "handshake_approval_note", "fs::read", 1),
        ],
    },
    Exception {
        why: "Makes or removes an empty folder only.",
        sites: &[
            ("lucidos-content/src/core/apps.rs", "new", "fs::create_dir_all", 1),
            ("lucidos-content/src/core/artifacts.rs", "new", "fs::create_dir_all", 1),
            ("lucidos-core/src/ports/scheduler/triggers/definition.rs", "remove_trigger_definition", "fs::remove_dir", 1),
            ("lucidos-runtime/src/runtime/python.rs", "execute_staged", "fs::create_dir_all", 1),
            ("lucidos-runtime/src/runtime/python.rs", "new", "fs::create_dir_all", 1),
        ],
    },
    Exception {
        why: "Deleting a whole folder never follows a link, and `.lucidos/` holds the parent still.",
        sites: &[
            ("lucidos-runtime/src/runtime/python.rs", "new", "fs::remove_dir_all", 1),
            ("lucidos-runtime/src/runtime/python.rs", "sweep_stale_run_dirs", "fs::remove_dir_all", 1),
            ("lucidos-tools/src/engine/tools/python.rs", "drop", "fs::remove_dir_all", 1),
            ("lucidos-tools/src/engine/tools/python.rs", "execute_python_background_tool", "fs::remove_dir_all", 1),
            ("lucidos-tools/src/engine/tools/python.rs", "execute_staged_and_clean_up_on_failure", "fs::remove_dir_all", 1),
        ],
    },
    Exception {
        why: "Git's own index, copied to a private folder.",
        sites: &[
            ("lucidos-content/src/core/artifacts.rs", "prepare_dirty_index", "fs::copy", 1),
        ],
    },
    Exception {
        why: "A file at the top of the repository has no folder to swap, and a link is stored as a link.",
        sites: &[
            ("lucidos-content/src/core/artifacts.rs", "new", "add_path", 1),
        ],
    },
    Exception {
        why: "It opens one name at a time below a pinned folder and refuses a link.",
        sites: &[
            ("lucidos-tools/src/engine/tools/app_lint.rs", "open_child", "fs::openat", 1),
        ],
    },
];

struct Source {
    rel: String,
    text: String,
}

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// The source without its test-only items. rustfmt closes an item at the indent
/// it opened on, so the item ends there.
fn without_test_items(text: &str) -> String {
    static TEST_GATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*#!?\[cfg\((?:any\(|all\()?test\b").unwrap());
    let mut kept = String::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if !TEST_GATE.is_match(line) {
            kept.push_str(line);
            kept.push('\n');
            continue;
        }
        if line.trim_start().starts_with("#!") {
            return String::new();
        }
        let indent = &line[..line.len() - line.trim_start().len()];
        for item in lines.by_ref() {
            let own = item
                .strip_prefix(indent)
                .is_some_and(|rest| !rest.starts_with([' ', '#', '/']));
            if own && item.ends_with([';', '}', ',']) {
                break;
            }
        }
    }
    kept
}

/// Files that only a test-gated `mod` names.
fn test_only_modules(path: &Path, text: &str) -> Vec<PathBuf> {
    static GATED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^#\[cfg\((?:any\(|all\()?test\b.*\]\n",
            r#"(?:#\[path = "([^"]+)"\]\n)?"#,
            r"(?:pub(?:\([^)]*\))? )?mod (\w+);",
        ))
        .unwrap()
    });
    let dir = path.parent().unwrap();
    let own = path.with_extension("");
    GATED
        .captures_iter(text)
        .flat_map(|found| match found.get(1) {
            Some(named) => vec![dir.join(named.as_str())],
            None => [dir, own.as_path()]
                .iter()
                .map(|at| at.join(format!("{}.rs", &found[2])))
                .collect(),
        })
        .collect()
}

fn sources() -> Vec<Source> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files: Vec<PathBuf> = SINGLE_FILES.iter().map(|rel| root.join(rel)).collect();
    for name in CRATES {
        rust_files(&root.join(name).join("src"), &mut files);
    }
    let texts: Vec<(PathBuf, String)> = files
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).unwrap();
            (path, text)
        })
        .collect();
    let test_only: BTreeSet<PathBuf> = texts
        .iter()
        .flat_map(|(path, text)| test_only_modules(path, text))
        .collect();
    texts
        .into_iter()
        .filter(|(path, _)| !test_only.contains(path))
        .map(|(path, text)| Source {
            rel: path.strip_prefix(&root).unwrap().display().to_string(),
            text: without_test_items(&text),
        })
        .filter(|source| !is_test_path(&source.rel))
        .collect()
}

/// Imports that would let a call go without its `fs::` prefix.
fn bare_imports(text: &str) -> Vec<String> {
    static FROM_FS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))? )?use [^;]*?\bfs::(\{[^}]*\}|\w+)").unwrap()
    });
    FROM_FS
        .captures_iter(text)
        .flat_map(|found| {
            let names: Vec<String> = found[1]
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|name| name.starts_with(|c: char| c.is_ascii_lowercase()))
                .filter(|name| *name != "self")
                .map(str::to_string)
                .collect();
            names
        })
        .collect()
}

/// Every call in `text` that opens, writes, moves or deletes by path, as
/// `(function, call)`.
fn path_calls(text: &str) -> Vec<(String, String)> {
    static FUNCTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bfn (\w+)").unwrap());
    static ALIAS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bfs as (\w+)").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\b(?:File::(?:open|create|create_new|options)|OpenOptions::new",
            r"|ServeDir::new|ServeFile::new|ImageReader::open|image::open)\(",
            r"|\.(?:add_path|add_all|update_all)\(",
        ))
        .unwrap()
    });
    let mut names = vec!["fs".to_string()];
    names.extend(ALIAS.captures_iter(text).map(|found| found[1].to_string()));
    let by_name = Regex::new(&format!(r"\b(?:{})::([a-z_]+)\(", names.join("|"))).unwrap();

    let mut function = String::new();
    let mut calls: Vec<(String, String)> = bare_imports(text)
        .into_iter()
        .map(|name| ("use".to_string(), name))
        .collect();
    for line in text.lines() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        if let Some(found) = FUNCTION.captures(line) {
            function = found[1].to_string();
        }
        let named = by_name
            .captures_iter(line)
            .filter(|found| !NAME_ONLY.contains(&&found[1]))
            .map(|found| format!("fs::{}", &found[1]));
        let other = OTHER
            .find_iter(line)
            .map(|found| found.as_str().trim_matches(['.', '(']).to_string());
        calls.extend(named.chain(other).map(|call| (function.clone(), call)));
    }
    calls
}

#[test]
fn every_path_based_file_use_is_pinned_or_has_a_reason() {
    let mut found: BTreeMap<(String, String, String), usize> = BTreeMap::new();
    for source in sources() {
        for (function, call) in path_calls(&source.text) {
            let site = (source.rel.clone(), function, call);
            *found.entry(site).or_default() += 1;
        }
    }
    let mut listed: BTreeMap<(String, String, String), usize> = BTreeMap::new();
    for exception in EXCEPTIONS {
        assert!(!exception.why.is_empty());
        for (file, function, call, count) in exception.sites {
            let site = (file.to_string(), function.to_string(), call.to_string());
            let repeated = listed.insert(site, *count);
            assert!(
                repeated.is_none(),
                "{file} {function} {call} is listed twice"
            );
        }
    }
    let differs = |from: &BTreeMap<(String, String, String), usize>,
                   other: &BTreeMap<(String, String, String), usize>| {
        from.iter()
            .filter(|(site, count)| other.get(*site) != Some(*count))
            .map(|((file, function, call), count)| format!("{file} {function} {call} {count}"))
            .collect::<Vec<_>>()
    };
    let (unlisted, stale) = (differs(&found, &listed), differs(&listed, &found));
    assert!(
        unlisted.is_empty() && stale.is_empty(),
        "Open a file agents can write through `pin_data_read`, `pin_data_write` or \
         `pin_contained`. If a call cannot reach one, list it here with its reason.\n\
         Not listed, or a different count: {unlisted:#?}\nListed but gone: {stale:#?}"
    );
}

#[test]
fn the_scan_sees_calls_under_any_name_and_skips_test_items() {
    let text = "\
use std::fs as disk;
use tokio::fs::{self, File, read_to_string};
fn one() {
    // fs::write(ignored)
    disk::write(a, b); tokio::fs::remove_file(c);
    std::fs::metadata(d);
}
#[cfg(test)]
fn helper() {
    std::fs::write(x, y);
}
#[cfg(test)]
use std::fs;
impl S {
    #[cfg(test)]
    fn gated(&self) {
        std::fs::write(x, y);
    }

    fn two(&self) {
        index.add_path(p); File::open(q); ServeDir::new(r);
    }
}
";
    let calls = path_calls(&without_test_items(text));
    let calls: Vec<(&str, &str)> = calls
        .iter()
        .map(|(function, call)| (function.as_str(), call.as_str()))
        .collect();
    assert_eq!(
        calls,
        [
            ("use", "read_to_string"),
            ("one", "fs::write"),
            ("one", "fs::remove_file"),
            ("two", "add_path"),
            ("two", "File::open"),
            ("two", "ServeDir::new"),
        ]
    );
}
