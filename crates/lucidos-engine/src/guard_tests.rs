use std::path::Path;

const READS_THE_TREE: &[&str] = &["CARGO_MANIFEST_DIR", "source_scan::", "route_scan::"];

const REPO_ROOT_CALLS: &[&str] = &["repo_root(", "repo_or_workspace_root("];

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
