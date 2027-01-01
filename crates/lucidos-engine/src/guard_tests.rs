use std::path::Path;

const READS_THE_TREE: &[&str] = &["CARGO_MANIFEST_DIR", "source_scan::", "route_scan::"];

const REPO_ROOT_CALLS: &[&str] = &["repo_root(", "repo_or_workspace_root(", "build_tree("];

fn reads_the_tree(line: &str) -> bool {
    READS_THE_TREE.iter().any(|m| line.contains(m))
        || REPO_ROOT_CALLS.iter().any(|call| {
            line.match_indices(call).any(|(at, _)| {
                !line[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
            })
        })
}

fn is_test_path(rel: &str) -> bool {
    rel.split('/').any(|part| {
        let base = part.strip_suffix(".rs").unwrap_or(part);
        base == "tests" || base.ends_with("_tests") || base.ends_with("_test")
    })
}

fn is_test_cfg(trimmed: &str) -> bool {
    let Some(predicate) = trimmed.strip_prefix("#[cfg(") else {
        return false;
    };
    predicate
        .split('"')
        .step_by(2)
        .flat_map(|unquoted| unquoted.split(|c: char| !(c.is_alphanumeric() || c == '_')))
        .any(|word| word == "test")
}

fn test_lines(rel: &str, lines: &[&str]) -> Vec<bool> {
    if is_test_path(rel) {
        return vec![true; lines.len()];
    }
    let mut test = vec![false; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if !is_test_cfg(trimmed) {
            continue;
        }
        let close = format!("{}}}", &line[..line.len() - trimmed.len()]);
        let mut item = i + 1;
        while lines.get(item).is_some_and(|l| {
            let l = l.trim_start();
            l.starts_with("#[") || l.starts_with("///")
        }) {
            item += 1;
        }
        let Some(first) = lines.get(item) else { break };
        let end = if first.trim_end().ends_with(';') {
            item
        } else {
            (item + 1..lines.len())
                .find(|&k| lines[k] == close)
                .unwrap_or(lines.len() - 1)
        };
        test[i..=end].iter_mut().for_each(|t| *t = true);
    }
    test
}

fn tree_reads_outside_guard_tests(rel: &str, text: &str) -> Vec<usize> {
    if rel
        .split('/')
        .any(|part| part.trim_end_matches(".rs") == "guard_tests")
    {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let test = test_lines(rel, &lines);
    let mut guard_end: Option<String> = None;
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some(end) = &guard_end {
            if *line == end {
                guard_end = None;
            }
            continue;
        }
        let trimmed = line.trim_start();
        let indent = &line[..line.len() - trimmed.len()];
        if trimmed.strip_prefix("pub(crate) ").unwrap_or(trimmed) == "mod guard_tests {" {
            guard_end = Some(format!("{indent}}}"));
            continue;
        }
        if test[i] && !trimmed.starts_with("//") && reads_the_tree(line) {
            found.push(i + 1);
        }
    }
    found
}

mod tests {
    use super::*;

    fn collect_price_keys(
        value: &serde_json::Value,
        price_key: &dyn Fn(&str) -> bool,
        rel: &str,
        hits: &mut Vec<String>,
    ) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, inner) in map {
                    let numeric = inner.is_number()
                        || inner
                            .as_object()
                            .is_some_and(|m| m.values().any(serde_json::Value::is_number));
                    if price_key(key) && numeric {
                        hits.push(format!("{rel}: \"{key}\""));
                    }
                    collect_price_keys(inner, price_key, rel, hits);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    collect_price_keys(item, price_key, rel, hits);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn no_rate_literal_lives_outside_the_price_table() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let per_million =
            regex::Regex::new(r"\d+\.\d+\s*/\s*(1e6|1_000_000(\.0)?)\b").expect("a regex");
        let price_key = |key: &str| {
            key.to_ascii_lowercase().contains("price")
                || ["uncached_in", "cache_read", "cache_write", "cache_write_1h"].contains(&key)
        };
        let mut hits = Vec::new();
        let mut stack = vec![crates.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("a readable dir").flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if path.is_dir() {
                    let skipped = ["target", "node_modules", "dist", "lucidos-eval"];
                    if !skipped.contains(&name.as_str()) && !name.starts_with('.') {
                        stack.push(path);
                    }
                    continue;
                }
                let rel = path
                    .strip_prefix(&crates)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                if rel.ends_with("llm/model_prices.json") || rel.ends_with("llm/model_prices.rs") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                if name.ends_with(".json") {
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                        collect_price_keys(&value, &price_key, &rel, &mut hits);
                    }
                } else if [".rs", ".ts", ".tsx"].iter().any(|ext| name.ends_with(ext)) {
                    for (n, line) in text.lines().enumerate() {
                        let price_literal = line.contains("ModelPrice {") && !line.contains("->");
                        if per_million.is_match(line) || price_literal {
                            hits.push(format!("{rel}:{}: {}", n + 1, line.trim()));
                        }
                    }
                }
            }
        }
        assert!(
            hits.is_empty(),
            "rates outside the price table:\n{}",
            hits.join("\n")
        );
    }

    /// Every Rust file under each crate's `src`, by its path from `crates`.
    fn production_sources(crates: &Path) -> Vec<(String, String)> {
        let mut sources = Vec::new();
        let mut stack: Vec<_> = std::fs::read_dir(crates)
            .expect("the crates folder")
            .flatten()
            .filter(|entry| entry.file_name() != "vendor")
            .map(|entry| entry.path().join("src"))
            .filter(|src| src.is_dir())
            .collect();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("a readable dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let rel = path.strip_prefix(crates).unwrap().display().to_string();
                    let text = std::fs::read_to_string(&path).expect("a readable source");
                    sources.push((rel, text));
                }
            }
        }
        sources
    }

    const ANY: &str = "any program";
    const OWN: &str = "Lucidos's own build, which the source store or the install guards";
    const BUNDLED_POSTGRES: &str = "the Postgres that ships with Lucidos";
    const FIXED_PATH: &str = "a system path that `PATH` does not pick";
    const THE_SANDBOX: &str = "the agent sandbox itself";
    const ONLY_TESTS: &str = "a helper that only tests call";

    /// The argument of each `Command::new(…)` in `text`, with the line it is on.
    fn command_starts(text: &str) -> Vec<(usize, String)> {
        const START: &str = "Command::new(";
        let mut starts = Vec::new();
        for (at, _) in text.match_indices(START) {
            let rest = &text[at + START.len()..];
            let mut depth = 1;
            let end = rest.find(|c| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                depth == 0
            });
            let argument = end.map_or(rest, |end| &rest[..end]).split_whitespace();
            let line = text[..at].matches('\n').count();
            starts.push((line, argument.collect::<Vec<_>>().join(" ")));
        }
        starts
    }

    /// An agent can write every folder that this user can write, so it can plant
    /// a program there. `lucidos_home::programs` is what starts one safely.
    #[test]
    fn every_program_start_goes_through_the_resolver_or_is_listed() {
        const LISTED: &[(&str, &str, &str)] = &[
            (
                "lucidos-cli/src/",
                ANY,
                "runs as an agent's or the owner's own command",
            ),
            (
                "lucidos-engine-bin/src/bin/",
                ANY,
                "maintainer tools, run by hand in a checkout",
            ),
            (
                "lucidos-agent-codex/src/codex.rs",
                "\"true\"",
                "a holder of variables, which never starts",
            ),
            (
                "lucidos-agent-runtime/src/runtime/pty.rs",
                "&spec.program",
                "the owner's own terminal",
            ),
            (
                "lucidos-gateway/src/private_child.rs",
                "std::env::current_exe().unwrap()",
                ONLY_TESTS,
            ),
            (
                "lucidos-home/src/disposable.rs",
                "program",
                "names its own fixed `PATH`, for disposable test installs",
            ),
            (
                "lucidos-agent-sandbox/src/helper/mod.rs",
                "\"/proc/self/exe\"",
                THE_SANDBOX,
            ),
            (
                "lucidos-agent-sandbox/src/helper/mod.rs",
                "program",
                THE_SANDBOX,
            ),
            (
                "lucidos-agent-sandbox/src/lib.rs",
                "seatbelt::SANDBOX_EXEC",
                THE_SANDBOX,
            ),
            (
                "lucidos-agent-sandbox/src/seatbelt.rs",
                "SANDBOX_EXEC",
                THE_SANDBOX,
            ),
            (
                "lucidos-store/src/core/agent_sandbox.rs",
                "program",
                THE_SANDBOX,
            ),
            (
                "lucidos-store/src/core/agent_sandbox.rs",
                "shell",
                "the owner's login shell where no sandbox applies (ADR 0968)",
            ),
            (
                "lucidos-agent-sandbox/src/seatbelt_log.rs",
                "\"/usr/bin/log\"",
                FIXED_PATH,
            ),
            (
                "lucidos-agent-sandbox/src/start_up.rs",
                "program",
                FIXED_PATH,
            ),
            ("lucidos-app/src/desktop.rs", "\"/bin/sh\"", FIXED_PATH),
            (
                "lucidos-app/src/lib.rs",
                "\"rundll32\"",
                "Windows, which has no agent sandbox",
            ),
            (
                "lucidos-gateway-storage/src/workspace_native_resume.rs",
                "LSOF",
                FIXED_PATH,
            ),
            (
                "lucidos-gateway/src/diagnostic_once.rs",
                "\"/usr/bin/osascript\"",
                FIXED_PATH,
            ),
            (
                "lucidos-gateway/src/host_logs_transport.rs",
                "\"/usr/bin/sftp\"",
                FIXED_PATH,
            ),
            (
                "lucidos-git/src/engine/worktree_cleanup_zfs.rs",
                "zfs",
                FIXED_PATH,
            ),
            ("lucidos-tailscale/src/lib.rs", "LSOF", FIXED_PATH),
            (
                "lucidos-app/src/desktop.rs",
                "pg_bin.join(\"pg_ctl\")",
                BUNDLED_POSTGRES,
            ),
            (
                "lucidos-gateway-storage/src/postgres.rs",
                ANY,
                BUNDLED_POSTGRES,
            ),
            (
                "lucidos-snapshot/src/core/backup/mod.rs",
                "bundled_pg_tool(name, &dir)?",
                BUNDLED_POSTGRES,
            ),
            ("lucidos-api-threads/src/api/history.rs", "&script", OWN),
            ("lucidos-app/src/client_log.rs", "exe", OWN),
            ("lucidos-app/src/desktop.rs", "&bundle.gateway_bin", OWN),
            (
                "lucidos-app/src/desktop.rs",
                "bundled_resources(&resources).gateway_bin",
                OWN,
            ),
            (
                "lucidos-app/src/desktop.rs",
                "resources.join(GATEWAY_RESOURCE_NAME)",
                OWN,
            ),
            ("lucidos-app/src/lib.rs", "exe", OWN),
            (
                "lucidos-engine-boot/src/engine/engine_version.rs",
                "exe",
                OWN,
            ),
            (
                "lucidos-engine-boot/src/engine/store_frontend.rs",
                "tree.join(\"scripts\").join(name)",
                OWN,
            ),
            ("lucidos-engine-boot/src/engine_build.rs", "script", OWN),
            (
                "lucidos-store/src/test_support.rs",
                "std::env::current_exe().unwrap()",
                ONLY_TESTS,
            ),
            (
                "lucidos-store/src/core/secret_reference/op.rs",
                "&cli.program",
                "a path from the resolver",
            ),
            ("lucidos-gateway/src/engine_builds.rs", "engine_bin", OWN),
            ("lucidos-gateway/src/main.rs", "engine", OWN),
            ("lucidos-gateway/src/server.rs", ANY, OWN),
            (
                "lucidos-gateway/src/snapshot_restore.rs",
                "&self.inner.engine_bin",
                OWN,
            ),
            ("lucidos-gateway/src/stack.rs", "engine_bin", OWN),
            (
                "lucidos-landing/src/engine/landing_lane/landing_check.rs",
                "&launcher",
                "the owner's landing check, whose helpers stay open (ADR 0922)",
            ),
            (
                "lucidos-source-store/src/https_fixture.rs",
                "\"python3\"",
                "a test server; `lib.rs` compiles the file only under test-support",
            ),
            (
                "lucidos-home/src/database_container.rs",
                "program.unwrap_or_else(|| name.into())",
                "an external database's tools, a known gap in `agent-sandbox.md`",
            ),
        ];
        const RESOLVER: &str = "lucidos-home/src/programs.rs";
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut found = std::collections::BTreeSet::new();
        for (rel, text) in production_sources(&crates) {
            if rel == RESOLVER {
                continue;
            }
            let lines: Vec<&str> = text.lines().collect();
            let test = test_lines(&rel, &lines);
            for (line, program) in command_starts(&text) {
                if !test[line] && !lines[line].trim_start().starts_with("//") {
                    found.insert((rel.clone(), program));
                }
            }
        }
        let covers = |row: &(&str, &str, &str), start: &(String, String)| {
            start.0.starts_with(row.0) && (row.1 == ANY || row.1 == start.1)
        };
        let strays: Vec<_> = found
            .iter()
            .filter(|start| !LISTED.iter().any(|row| covers(row, start)))
            .collect();
        assert!(
            strays.is_empty(),
            "start these through `lucidos_home::programs`, and git through \
             `core::git::git_cmd` or `offline_git`: {strays:#?}"
        );
        for row in LISTED {
            assert!(
                found.iter().any(|start| covers(row, start)),
                "{} starts no `{}` any more, so drop its row ({})",
                row.0,
                row.1,
                row.2
            );
        }
    }

    #[test]
    fn a_program_start_is_read_across_lines_and_nested_calls() {
        let text = "let a = Command::new(\n    dir.join(\"x\"),\n);\nCommand::new(\"git\")";
        let starts = command_starts(text);
        assert_eq!(starts[0], (0, "dir.join(\"x\"),".to_string()));
        assert_eq!(starts[1], (3, "\"git\"".to_string()));
    }

    /// Agents can write the checkout and not the store's two trees. So whatever
    /// this engine starts or believes comes from those, and only work on the
    /// repository itself uses the checkout.
    #[test]
    fn every_reader_of_the_source_says_which_copy_it_means() {
        const CHECKOUT: &str = "the checkout";
        const BUILD_TREE: &str = "the build tree";
        const FRONTEND_TREE: &str = "the frontend tree";
        const LISTED: &[(&str, &str, &str)] = &[
            (
                "lucidos-api/src/api/sdk.rs",
                BUILD_TREE,
                "the SDK scripts, only while it is also this engine's own checkout",
            ),
            (
                "lucidos-api/src/api/sdk.rs",
                CHECKOUT,
                "a comparison with the build tree, so a store's engine reads no checkout",
            ),
            (
                "lucidos-engine-boot/src/engine/owner_message.rs",
                CHECKOUT,
                "the commit of `main`, which the store's record then judges",
            ),
            (
                "lucidos-engine/src/engine/engine_impl/construction.rs",
                FRONTEND_TREE,
                "the system knowhow and the system widgets",
            ),
            (
                "lucidos-engine-boot/src/frontend_tasks.rs",
                CHECKOUT,
                "it receives a copy of the store's dependencies and generated files",
            ),
            (
                "lucidos-core/src/engine/git_ops/worktree.rs",
                CHECKOUT,
                "threads branch from it and Apply updates it, through sandboxed git",
            ),
            (
                "lucidos-engine-boot/src/engine/build_source.rs",
                CHECKOUT,
                "a store's trusted commits are compared with its `main`",
            ),
            (
                "lucidos-api-threads/src/api/history.rs",
                BUILD_TREE,
                "the versions it reports and the relaunch script it starts",
            ),
            (
                "lucidos-engine-boot/src/engine/build_source.rs",
                BUILD_TREE,
                "the folder that builds compile",
            ),
            (
                "lucidos-engine-boot/src/engine/changelog.rs",
                BUILD_TREE,
                "the changelog of the running version",
            ),
            (
                "lucidos-engine-boot/src/engine_build.rs",
                BUILD_TREE,
                "the build script and the published binaries",
            ),
        ];
        let read = regex::Regex::new(
            r"\bpaths::(?:(repo_root|repo_or_workspace_root)|(build_tree|script)|(frontend_tree))\b",
        )
        .unwrap();
        let grouped = regex::Regex::new(r"crate::paths::\{").unwrap();
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut found = std::collections::BTreeSet::new();
        for (rel, text) in production_sources(&crates) {
            assert!(
                !grouped.is_match(&text),
                "{rel} imports from `paths` in a group, which this test cannot read"
            );
            let lines: Vec<&str> = text.lines().collect();
            let test = test_lines(&rel, &lines);
            for (line, _) in lines.iter().zip(test).filter(|(_, test)| !test) {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                for hit in read.captures_iter(line) {
                    let which = if hit.get(1).is_some() {
                        CHECKOUT
                    } else if hit.get(2).is_some() {
                        BUILD_TREE
                    } else {
                        FRONTEND_TREE
                    };
                    found.insert((rel.clone(), which));
                }
            }
        }
        let listed: std::collections::BTreeSet<_> = LISTED
            .iter()
            .map(|(rel, which, _)| (rel.to_string(), *which))
            .collect();
        assert_eq!(
            found, listed,
            "list each reader with its reason, and drop a row that no code needs"
        );
    }

    #[test]
    fn no_preference_key_is_spelled_outside_the_catalog() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let catalog = crates.join("lucidos-store/src/core/preference_catalog.rs");
        let literal = regex::Regex::new(r#""([a-z][a-z0-9_\-]*)""#).unwrap();
        let context = regex::Regex::new(r"PreferenceStore|\bkey\b").unwrap();
        let mut scanned = 0;
        let mut offenders = Vec::new();
        let mut stack = vec![crates];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name();
                if path.is_dir() {
                    if !matches!(name.to_str(), Some("target" | "node_modules" | "dist")) {
                        stack.push(path);
                    }
                    continue;
                }
                if path.extension().is_none_or(|ext| ext != "rs") || path == catalog {
                    continue;
                }
                let Ok(source) = std::fs::read_to_string(&path) else {
                    continue;
                };
                scanned += 1;
                for (n, line) in source.lines().enumerate() {
                    for capture in literal.captures_iter(line) {
                        let word = &capture[1];
                        let Some(spec) = crate::core::preference_catalog::spec(word) else {
                            continue;
                        };
                        let distinctive = spec.key.contains(['_', '-']);
                        if distinctive || context.is_match(line) {
                            offenders.push(format!("{}:{}: {word}", path.display(), n + 1));
                        }
                    }
                }
            }
        }
        assert!(scanned > 500, "the walk found only {scanned} Rust files");
        assert!(
            offenders.is_empty(),
            "a preference key is spelled outside the catalog; read it through its \
         `prefs::` handle instead:\n{}",
            offenders.join("\n")
        );
    }

    /// A `.env` is found by walking up from the working folder, through folders
    /// that agents can write, and it sets variables for the unsandboxed engine.
    #[test]
    fn no_crate_loads_a_dotenv_file() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let manifests: Vec<_> = std::fs::read_dir(crates)
            .expect("read crates/")
            .flatten()
            .map(|entry| entry.path().join("Cargo.toml"))
            .filter(|manifest| manifest.is_file())
            .collect();
        assert!(manifests.len() > 20, "found only {}", manifests.len());
        for manifest in manifests {
            let text = std::fs::read_to_string(&manifest).expect("read Cargo.toml");
            assert!(!text.contains("dotenv"), "{}", manifest.display());
        }
    }

    #[test]
    fn every_test_that_reads_the_source_tree_is_a_guard_test() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut found = Vec::new();
        for crate_name in ["lucidos-core", "lucidos-engine", "lucidos-api"] {
            let src = crates.join(crate_name).join("src");
            let mut stack = vec![src.clone()];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir).expect("read_dir").flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                        continue;
                    }
                    let rel = path
                        .strip_prefix(&src)
                        .expect("under src")
                        .to_string_lossy()
                        .replace('\\', "/");
                    let text = std::fs::read_to_string(&path).expect("read source");
                    for line in tree_reads_outside_guard_tests(&rel, &text) {
                        found.push(format!("{crate_name}/src/{rel}:{line}"));
                    }
                }
            }
        }
        found.sort();
        assert!(
            found.is_empty(),
            "these tests read the source tree but sit outside a `mod guard_tests`, \
             so no /harden round runs them. Move each into one:\n  {}",
            found.join("\n  ")
        );
    }

    #[test]
    fn a_test_reading_the_tree_outside_guard_tests_is_caught() {
        let reader = "    let dir = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"src\");";
        let inline = format!(
            "fn production() {{}}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn scans() {{\n{reader}\n    }}\n}}\n"
        );
        assert_eq!(tree_reads_outside_guard_tests("engine/x.rs", &inline), [7]);

        let guarded = format!(
            "#[cfg(test)]\nmod tests {{\n    mod guard_tests {{\n        fn scans() {{\n{reader}\n        }}\n    }}\n\n    fn after() {{\n{reader}\n    }}\n}}\n"
        );
        assert_eq!(
            tree_reads_outside_guard_tests("engine/x.rs", &guarded),
            [10],
            "inside guard_tests is fine, after it is not"
        );

        let test_file = format!("fn scans() {{\n{reader}\n}}\n");
        assert_eq!(
            tree_reads_outside_guard_tests("engine/x_tests.rs", &test_file),
            [2]
        );
        assert!(tree_reads_outside_guard_tests("engine/guard_tests.rs", &test_file).is_empty());

        let declared = format!(
            "#[cfg(test)]\nmod tests;\n\npub fn root() {{\n{reader}\n    canonical_repo_root();\n}}\n"
        );
        assert!(
            tree_reads_outside_guard_tests("engine/x.rs", &declared).is_empty(),
            "a `#[cfg(test)] mod tests;` declaration makes nothing after it test code"
        );
        let helper = "#[cfg(test)]\nmod tests {\n    fn a() {\n        crate::paths::repo_root();\n        canonical_repo_root();\n    }\n}\n";
        assert_eq!(
            tree_reads_outside_guard_tests("engine/x.rs", helper),
            [4],
            "repo_root( counts as a whole name only"
        );
        let method =
            "#[cfg(test)]\nmod tests {\n    fn a() {\n        engine.repo_root();\n    }\n}\n";
        assert!(
            tree_reads_outside_guard_tests("engine/x.rs", method).is_empty(),
            "a .repo_root() method is not the checkout"
        );

        let combined = format!(
            "#[cfg(all(test, unix))]\nmod tests {{\n    fn scans() {{\n{reader}\n    }}\n}}\n"
        );
        assert_eq!(
            tree_reads_outside_guard_tests("engine/x.rs", &combined),
            [4]
        );
        let nested = format!(
            "mod inner {{\n    #[cfg(test)]\n    mod tests {{\n        fn scans() {{\n{reader}\n        }}\n    }}\n}}\n"
        );
        assert_eq!(tree_reads_outside_guard_tests("engine/x.rs", &nested), [5]);
        let feature = format!("#[cfg(feature = \"e2e-test-hooks\")]\nfn hook() {{\n{reader}\n}}\n");
        assert!(
            tree_reads_outside_guard_tests("engine/x.rs", &feature).is_empty(),
            "a quoted feature name holding `test` is not a test cfg"
        );

        let production = format!("pub fn root() {{\n{reader}\n}}\n");
        assert!(
            tree_reads_outside_guard_tests("paths.rs", &production).is_empty(),
            "production code reading the tree is not a test"
        );
    }

    fn production_source(source: &str) -> String {
        let mut production = String::new();
        let mut rest = source;
        while let Some(at) = rest.find("\n#[cfg(test)]\n") {
            let (before, from) = rest.split_at(at);
            let item = from
                .lines()
                .skip(2)
                .find(|line| !line.starts_with("#["))
                .unwrap_or("");
            let names_a_module = item.starts_with("mod ") || item.starts_with("pub mod ");
            let body_end = from.find("\n}\n").map(|end| end + "\n}\n".len());
            match body_end {
                Some(end) if names_a_module && item.trim_end().ends_with('{') => {
                    production.push_str(before);
                    rest = from.split_at(end).1;
                }
                _ => {
                    let (kept, after) = from.split_at("\n#[cfg(test)]\n".len());
                    production.push_str(before);
                    production.push_str(kept);
                    rest = after;
                }
            }
        }
        production.push_str(rest);
        production
    }

    #[test]
    fn a_file_a_binary_embeds_requires_a_restart() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .unwrap();
        const NOT_IN_A_RESTARTED_BINARY: &[&str] = &["lucidos-app", "lucidos-e2e"];
        let include = regex::Regex::new(r#"include_(?:str|bytes)!\(\s*"([^"]+)"\s*\)"#).unwrap();
        let mut embedded = Vec::new();
        for crate_dir in std::fs::read_dir(root.join("crates")).unwrap() {
            let crate_dir = crate_dir.unwrap().path();
            let name = crate_dir.file_name().unwrap().to_string_lossy().to_string();
            if NOT_IN_A_RESTARTED_BINARY.contains(&name.as_str()) {
                continue;
            }
            let mut dirs = vec![crate_dir.join("src")];
            while let Some(dir) = dirs.pop() {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries {
                    let path = entry.unwrap().path();
                    let file_name = path.file_name().unwrap().to_string_lossy().to_string();
                    if file_name.ends_with("tests") || file_name.ends_with("tests.rs") {
                        continue;
                    }
                    if path.is_dir() {
                        dirs.push(path);
                        continue;
                    }
                    if !file_name.ends_with(".rs") {
                        continue;
                    }
                    let source = std::fs::read_to_string(&path).unwrap();
                    if source.contains("#![cfg(test)]")
                        || source.contains(r#"#![cfg(any(test, feature = "test-support"))]"#)
                    {
                        continue;
                    }
                    for literal in include.captures_iter(&production_source(&source)) {
                        let raw = path.parent().unwrap().join(&literal[1]);
                        let mut lexical = std::path::PathBuf::new();
                        for comp in raw.components() {
                            match comp {
                                std::path::Component::CurDir => {}
                                std::path::Component::ParentDir => {
                                    lexical.pop();
                                }
                                other => lexical.push(other),
                            }
                        }
                        let target = raw
                            .canonicalize()
                            .unwrap_or_else(|e| panic!("{} embeds {raw:?}: {e}", path.display()));
                        assert_eq!(
                            lexical,
                            target,
                            "{} embeds {} via a symlink; point at the canonical path instead",
                            path.display(),
                            &literal[1]
                        );
                        let relative = target.strip_prefix(&root).unwrap();
                        embedded.push(relative.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }
        assert!(
            embedded.len() > 20,
            "the scan found only {embedded:?}, so it no longer reads the sources"
        );
        let missed: Vec<&String> = embedded
            .iter()
            .filter(|f| !crate::engine::git_ops::files_require_restart(&[f.to_string()]))
            .collect();
        assert!(
            missed.is_empty(),
            "a binary embeds these, but an Apply that edits one offers no restart: {missed:?}. \
             Add each to EMBEDDED_FILES in restart_detection.rs."
        );
        let generated: Vec<&String> = embedded
            .iter()
            .filter(|f| {
                crate::codegen_inputs::GENERATED_DIRS
                    .iter()
                    .any(|dir| f.starts_with(&format!("{dir}/")))
            })
            .collect();
        assert!(
            generated.is_empty(),
            "a binary embeds these generated files: {generated:?}"
        );
    }
}
