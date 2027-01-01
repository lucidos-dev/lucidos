use super::*;
use std::collections::HashMap;

fn envs(cmd: &tokio::process::Command) -> HashMap<String, Option<String>> {
    cmd.as_std()
        .get_envs()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.map(|v| v.to_string_lossy().into_owned()),
            )
        })
        .collect()
}

fn git_reads(cmd: &tokio::process::Command, key: &str) -> Option<String> {
    let mut std_cmd = std::process::Command::new("git");
    for (name, value) in cmd.as_std().get_envs() {
        match value {
            Some(value) => std_cmd.env(name, value),
            None => std_cmd.env_remove(name),
        };
    }
    let dir = tempfile::TempDir::new().unwrap();
    let out = std_cmd
        .args(["config", "--get", key])
        .current_dir(dir.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", dir.path())
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn cleared() -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    cmd.env_remove(COUNT);
    cmd
}

#[test]
fn vars_number_the_pairs_in_order() {
    let vars = git_config_vars([("a.b", "1"), ("c.d", "2")]);
    assert_eq!(
        vars,
        [
            ("GIT_CONFIG_KEY_0", "a.b"),
            ("GIT_CONFIG_VALUE_0", "1"),
            ("GIT_CONFIG_KEY_1", "c.d"),
            ("GIT_CONFIG_VALUE_1", "2"),
            ("GIT_CONFIG_COUNT", "2"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
    );
}

#[test]
fn git_reads_every_appended_pair() {
    let mut cmd = cleared();
    append_git_config(&mut cmd, &AUTO_MAINTENANCE_OFF);
    for (key, value) in AUTO_MAINTENANCE_OFF {
        assert_eq!(git_reads(&cmd, key).as_deref(), Some(value), "{key}");
    }
    assert_eq!(envs(&cmd).get(COUNT), Some(&Some("2".to_string())));
}

#[test]
fn an_earlier_pair_survives_and_a_same_key_pair_is_replaced() {
    let mut cmd = cleared();
    let (gc_key, _) = AUTO_MAINTENANCE_OFF[1];
    cmd.envs(git_config_vars([("user.name", "Kept"), (gc_key, "6700")]));
    append_git_config(&mut cmd, &AUTO_MAINTENANCE_OFF);
    let vars = envs(&cmd);
    assert_eq!(vars.get(COUNT), Some(&Some("3".to_string())));
    assert_eq!(
        vars.get("GIT_CONFIG_KEY_0"),
        Some(&Some("user.name".to_string()))
    );
    for (key, value) in AUTO_MAINTENANCE_OFF {
        assert_eq!(git_reads(&cmd, key).as_deref(), Some(value), "{key}");
    }
    assert_eq!(git_reads(&cmd, "user.name").as_deref(), Some("Kept"));
}

#[test]
fn appending_the_same_pairs_twice_changes_nothing() {
    let mut once = cleared();
    append_git_config(&mut once, &AUTO_MAINTENANCE_OFF);
    let mut twice = cleared();
    append_git_config(&mut twice, &AUTO_MAINTENANCE_OFF);
    append_git_config(&mut twice, &AUTO_MAINTENANCE_OFF);
    assert_eq!(envs(&once), envs(&twice));
}

#[test]
fn a_later_layer_that_resets_the_count_gets_the_pairs_back() {
    let mut cmd = cleared();
    append_git_config(&mut cmd, &AUTO_MAINTENANCE_OFF);
    cmd.envs(git_config_vars([("user.name", "Later")]));
    keep_auto_maintenance_off(&mut cmd);
    assert_eq!(envs(&cmd).get(COUNT), Some(&Some("3".to_string())));
    for (key, value) in AUTO_MAINTENANCE_OFF {
        assert_eq!(git_reads(&cmd, key).as_deref(), Some(value), "{key}");
    }
    assert_eq!(git_reads(&cmd, "user.name").as_deref(), Some("Later"));
}

#[test]
fn keeping_the_pairs_adds_nothing_where_no_count_is_overridden() {
    let mut cmd = tokio::process::Command::new("git");
    keep_auto_maintenance_off(&mut cmd);
    assert!(envs(&cmd).is_empty());
}

#[test]
fn a_cleared_command_that_removed_the_count_gets_the_pairs_alone() {
    let mut cmd = tokio::process::Command::new("git");
    cmd.env_clear().env_remove(COUNT);
    keep_auto_maintenance_off_after_clear(&mut cmd);
    assert_eq!(
        envs(&cmd).get(COUNT),
        Some(&Some(AUTO_MAINTENANCE_OFF.len().to_string()))
    );
    for (key, value) in AUTO_MAINTENANCE_OFF {
        assert_eq!(git_reads(&cmd, key).as_deref(), Some(value), "{key}");
    }
}

/// INVARIANT: The two config names and the count variable are written once.
/// Tests may set the opposite value in a repository; shipping code may not.
#[test]
fn the_config_names_live_only_in_their_definitions() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let quoted = |name: &str| format!("\"{name}\"");
    let names: Vec<String> = AUTO_MAINTENANCE_OFF
        .iter()
        .map(|(key, _)| quoted(key))
        .chain([quoted(COUNT)])
        .collect();
    let allowed = [
        "lucidos-events/src/core/git.rs",
        "lucidos-events/src/core/git_config_env.rs",
    ];
    let mut found = Vec::new();
    let mut dirs = vec![crates.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if !matches!(
                    name.as_str(),
                    "vendor" | "tests" | "node_modules" | "target"
                ) {
                    dirs.push(path);
                }
                continue;
            }
            if !name.ends_with(".rs") || name.ends_with("_tests.rs") {
                continue;
            }
            let rel = path
                .strip_prefix(&crates)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if allowed.contains(&rel.as_str()) {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            for literal in &names {
                if text.contains(literal.as_str()) {
                    found.push(format!("{rel}: {literal}"));
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "restated outside the definition: {found:?}"
    );
}
