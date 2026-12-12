pub use super::*;

mod guard_tests {
    #[test]
    fn nothing_reads_the_enabled_column_of_models() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let statement = regex::Regex::new(r"\b(?:FROM|UPDATE|INTO|JOIN)\s+models\b").unwrap();
        let enabled = regex::Regex::new(r"\benabled\b").unwrap();
        let mut offenders = Vec::new();
        let sources = std::process::Command::new("git")
            .args(["ls-files", "-z", "--", "*.rs"])
            .current_dir(&crates)
            .output()
            .expect("list tracked Rust sources");
        assert!(
            sources.status.success(),
            "{}",
            String::from_utf8_lossy(&sources.stderr)
        );
        let paths = std::str::from_utf8(&sources.stdout).unwrap();
        for relative in paths.split('\0').filter(|path| !path.is_empty()) {
            let path = crates.join(relative);
            if path
                .file_name()
                .is_some_and(|name| name == "chat_ladder_tests.rs")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for found in statement.find_iter(&text) {
                let start = text[..found.start()].rfind('"').map_or(0, |i| i + 1);
                let end = text[found.end()..]
                    .find('"')
                    .map_or(text.len(), |i| found.end() + i);
                if enabled.is_match(&text[start..end]) {
                    offenders.push(format!("{}: {}", path.display(), &text[start..end]));
                }
            }
        }
        assert!(offenders.is_empty(), "{offenders:#?}");
    }

    #[test]
    fn only_the_agent_spawn_sets_the_marker() {
        use crate::test_support::source_scan::production_sources;
        let allowed = [
            "runtime/agent_run_marker.rs",
            "runtime/spawn_env.rs",
            "core/environment_variables.rs",
        ];
        for (rel, text) in production_sources() {
            if allowed.contains(&rel.as_str()) {
                continue;
            }
            assert!(
                !text.contains("AGENT_RUN_ENV") && !text.contains("LUCIDOS_AGENT_RUN"),
                "{rel} names the agent run marker; only the agent spawn may set it"
            );
        }
    }

    #[test]
    fn the_daemon_launchers_drop_the_marker() {
        let marker = super::agent_run_marker::AGENT_RUN_ENV;
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/lib/workspace.sh");
        let script = std::fs::read_to_string(&path).expect("read workspace.sh");
        assert!(
            script.contains(&format!("AGENT_RUN_ENV=\"{marker}\"")),
            "workspace.sh names the marker as the engine does"
        );
        for launch in [
            "run_gateway_supervised \"$(gateway_data_dir)\"",
            "exec perl \"$WORKSPACE_LIB_DIR/build_watch_exec.pl\"",
        ] {
            let line = script
                .lines()
                .find(|line| line.contains(launch))
                .unwrap_or_else(|| panic!("workspace.sh launches `{launch}`"));
            assert!(
                line.contains("unset \"$AGENT_RUN_ENV\""),
                "`{launch}` must be exec'd without the marker: {line}"
            );
        }
    }

    #[test]
    fn no_production_source_opens_a_pty_outside_this_module() {
        let markers = [
            "/dev/ptmx",
            "rustix::pty",
            "openpty",
            "posix_openpt",
            "forkpty",
        ];
        let offenders: Vec<String> = crate::test_support::source_scan::production_sources()
            .into_iter()
            .filter(|(rel, _)| rel != "runtime/pty.rs")
            .filter(|(_, text)| markers.iter().any(|marker| text.contains(marker)))
            .map(|(rel, _)| rel)
            .collect();
        assert!(
            offenders.is_empty(),
            "every PTY spawns through runtime/pty.rs: {offenders:?}"
        );
    }
}
