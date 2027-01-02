use super::*;

fn test_config(worktree: &Path) -> CodexConfig {
    CodexConfig {
        codex_bin: std::ffi::OsString::from("codex"),
        worktree_path: worktree.to_path_buf(),
        system_prompt: None,
        session_context: None,
        model: None,
        reasoning_effort: None,
        image_scratch: None,
        sandbox_writable_roots: Vec::new(),
        sandbox: crate::runtime::agent_sandbox::Sandbox::unsandboxed(),
        login_shell: true,
        env_removed: Vec::new(),
        env: vec![
            (
                std::ffi::OsString::from("LUCIDOS_WORKSPACE"),
                std::ffi::OsString::from("/ws"),
            ),
            (
                std::ffi::OsString::from("LUCIDOS_THREAD_ID"),
                std::ffi::OsString::from("00000000-0000-0000-0000-000000000123"),
            ),
            (
                std::ffi::OsString::from("LUCIDOS_API_BASE_URL"),
                std::ffi::OsString::from("http://127.0.0.1:5173"),
            ),
        ],
    }
}

fn collect_args(cmd: &tokio::process::Command) -> Vec<String> {
    cmd.as_std()
        .get_args()
        .map(|s| s.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn exec_requires_a_codex_release_with_standing_deny_hooks() {
    assert!(supports_exec_command_hook("0.170.0"));
    assert!(supports_exec_command_hook("0.171.0"));
    assert!(!supports_exec_command_hook("0.169.0"));
    assert!(!supports_exec_command_hook("unknown"));
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn codex_runs_its_own_sandbox_only_while_lucidos_runs_none() {
    let mut config = test_config(Path::new("/tmp/wt"));
    assert_eq!(codex_sandbox_mode(&config), "workspace-write");
    config.sandbox = crate::runtime::agent_sandbox::Sandbox::inherited();
    assert_eq!(codex_sandbox_mode(&config), "workspace-write");
    config.sandbox = crate::runtime::agent_sandbox::Sandbox::enforced_for_test(Default::default());
    assert_eq!(codex_sandbox_mode(&config), "danger-full-access");
    let cmd = build_codex_turn_command(&config, None, None, None, &[]).expect("command");
    let args = collect_args(&cmd);
    let at = args
        .iter()
        .position(|a| a == "--sandbox")
        .expect("--sandbox");
    assert_eq!(args[at + 1], "danger-full-access");
}

#[test]
fn codex_writes_its_worktree_its_roots_and_its_home() {
    let roots = confined_write_roots(
        Path::new("/ws/.lucidos/worktrees/t1"),
        &[PathBuf::from("/repo/.git"), PathBuf::from("/ws/data")],
        codex_home(&[], Some(Path::new("/home/u"))),
    );
    assert_eq!(
        roots,
        [
            "/ws/.lucidos/worktrees/t1",
            "/repo/.git",
            "/ws/data",
            "/home/u/.codex"
        ]
        .map(PathBuf::from)
    );
    let pinned = [("CODEX_HOME".to_string(), "/elsewhere".to_string())];
    assert_eq!(
        codex_home(&pinned, Some(Path::new("/home/u"))),
        Some(PathBuf::from("/elsewhere"))
    );
}

#[test]
fn fresh_turn_command_layout() {
    let config = test_config(Path::new("/tmp/wt"));
    let cmd =
        build_codex_turn_command(&config, None, None, None, &[]).expect("unsandboxed command");
    let args = collect_args(&cmd);
    assert_eq!(args[0], "exec");
    assert!(
        args.contains(&"--json".to_string()),
        "JSONL output is the wire contract"
    );
    let sandbox_idx = args
        .iter()
        .position(|a| a == "--sandbox")
        .expect("--sandbox");
    assert_eq!(args[sandbox_idx + 1], "workspace-write");
    assert!(
        args.windows(2)
            .any(|w| w[0] == "-c" && w[1] == "sandbox_workspace_write.network_access=true"),
        "coding tasks need cargo/npm network access inside the sandbox"
    );
    assert_eq!(
        args.last().map(String::as_str),
        Some("-"),
        "the trailing positional must read the prompt from stdin"
    );
    assert!(
        !args.iter().any(|a| a == "resume"),
        "fresh turn must not resume"
    );
    assert!(!args.iter().any(|a| a == "-m"), "no model flag when unset");
    assert!(
        args.windows(2)
            .any(|w| w[0] == "-c" && w[1] == "model_reasoning_summary=\"detailed\""),
        "codex's default summary mode emits no reasoning — the Thinking step needs this"
    );
    assert!(
        args.windows(2)
            .any(|w| w[0] == "-c" && w[1] == "project_doc_fallback_filenames=[\"CLAUDE.md\"]"),
        "no AGENTS.md ships (ADR 0004) — CLAUDE.md fallback is the CC-parity project doc"
    );
    assert!(
        args.windows(2)
            .any(|w| w[0] == "-c" && w[1] == "project_doc_max_bytes=65536"),
        "codex's 32KiB default would truncate Lucidos' ~29KiB CLAUDE.md soon"
    );
    assert!(!args.iter().any(|a| a.starts_with("allow_login_shell")));
}

#[test]
fn with_the_ps_shim_codex_runs_no_login_shell() {
    let mut config = test_config(Path::new("/tmp/wt"));
    config.login_shell = false;
    let cmd = build_codex_turn_command(&config, None, None, None, &[]).expect("command");
    let args = collect_args(&cmd);
    assert!(args
        .windows(2)
        .any(|w| w[0] == "-c" && w[1] == "allow_login_shell=false"));
}

#[test]
fn the_exec_hooks_argument_reads_as_toml_with_every_session_hook() {
    let config = test_config(Path::new("/tmp/wt"));
    let cmd = build_codex_turn_command(&config, None, None, None, &[]).expect("command");
    let args = collect_args(&cmd);
    let argument = args.iter().find(|a| a.starts_with("hooks="));
    let parsed: serde_json::Value =
        toml::from_str(argument.expect("a hooks argument")).expect("valid TOML");
    assert_eq!(parsed["hooks"], session_hooks());
}

#[test]
fn max_effort_is_model_scoped_in_exec_driver() {
    let config = test_config(Path::new("/tmp/wt"));
    let cmd = build_codex_turn_command(&config, Some("gpt-5.6-sol"), Some("max"), None, &[])
        .expect("unsandboxed command");
    let args = collect_args(&cmd);
    assert!(
        args.windows(2)
            .any(|w| w[0] == "-c" && w[1] == "model_reasoning_effort=\"max\""),
        "GPT-5.6 models advertise Max and must receive it; got {args:?}"
    );

    let cmd = build_codex_turn_command(&config, Some("gpt-5.5"), Some("max"), None, &[])
        .expect("unsandboxed command");
    let args = collect_args(&cmd);
    assert!(
        !args
            .iter()
            .any(|a| a.starts_with("model_reasoning_effort=")),
        "Max must be omitted for pre-5.6 models"
    );

    let cmd = build_codex_turn_command(&config, None, Some("max"), None, &[])
        .expect("unsandboxed command");
    let args = collect_args(&cmd);
    assert!(
        !args
            .iter()
            .any(|a| a.starts_with("model_reasoning_effort=")),
        "Max must be omitted when the default model is unknown"
    );
}

#[test]
fn resume_turn_places_global_flags_before_subcommand() {
    let config = test_config(Path::new("/tmp/wt"));
    let cmd =
        build_codex_turn_command(&config, Some("gpt-5.5"), Some("high"), Some("sid-123"), &[])
            .expect("unsandboxed command");
    let args = collect_args(&cmd);
    let resume_idx = args.iter().position(|a| a == "resume").expect("resume");
    for flag in ["--json", "--sandbox", "-m", "-c"] {
        let idx = args
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("{flag} present"));
        assert!(
            idx < resume_idx,
            "{flag} must precede the resume subcommand (codex rejects it after)"
        );
    }
    assert_eq!(args[resume_idx + 1], "sid-123");
    assert_eq!(args[resume_idx + 2], "--");
    assert_eq!(args[resume_idx + 3], "-");
}

#[test]
fn the_stdin_marker_follows_the_separator() {
    let config = test_config(Path::new("/tmp/wt"));
    let imgs = vec![PathBuf::from("/tmp/a.png")];
    for resume in [None, Some("sid-123")] {
        let cmd = build_codex_turn_command(&config, None, None, resume, &imgs)
            .expect("unsandboxed command");
        let args = collect_args(&cmd);
        let n = args.len();
        assert_eq!(
            &args[n - 2..],
            ["--", "-"],
            "resume {resume:?}: `-` must follow `--`; got {args:?}"
        );
    }
}

#[test]
fn turn_command_wires_lucidos_mcp_server() {
    let config = test_config(Path::new("/tmp/wt"));
    let cmd =
        build_codex_turn_command(&config, None, None, None, &[]).expect("unsandboxed command");
    let args = collect_args(&cmd);
    for expected in lucidos_mcp_server_config_overrides(&config.env) {
        assert!(
            args.windows(2).any(|w| w[0] == "-c" && w[1] == expected),
            "missing -c {expected}; got {args:?}"
        );
    }
    assert!(
        args.windows(2).any(|w| w[0] == "-c"
            && w[1].starts_with("mcp_servers.lucidos.env={")
            && w[1].contains("LUCIDOS_WORKSPACE")
            && w[1].contains("LUCIDOS_THREAD_ID")
            && w[1].contains("LUCIDOS_API_BASE_URL")),
        "the lucidos MCP child must receive explicit env; Codex does not inherit \
         the app-server/exec process env into MCP subprocesses. got {args:?}"
    );
    assert!(
        args.windows(2).any(|w| w[0] == "-c"
            && w[1].starts_with("mcp_servers.lucidos.tools=")
            && w[1].contains("ask_user_question")
            && w[1].contains("approval_mode")
            && w[1].contains("approve")),
        "the question MCP tool must be pre-approved for non-interactive Codex. got {args:?}"
    );
}

#[test]
fn mcp_child_gets_the_origin_token_by_name_only() {
    let mut config = test_config(Path::new("/tmp/wt"));
    use lucidos_core::lucidos_gateway_constants::{ENV_RESTORE_GENERATION, NO_RESTORE_GENERATION};

    config
        .env
        .push((ENV_RESTORE_GENERATION.into(), NO_RESTORE_GENERATION.into()));
    let secret = "origin-token-secret-value";
    config.env.push((
        std::ffi::OsString::from(crate::core::subprocess_origin::ENV_AGENT_ORIGIN_TOKEN),
        std::ffi::OsString::from(secret),
    ));
    let json = lucidos_mcp_server_config_json(&config.env);
    assert_eq!(
        json["env_vars"],
        serde_json::json!([crate::core::subprocess_origin::ENV_AGENT_ORIGIN_TOKEN])
    );
    assert_eq!(json["env"][ENV_RESTORE_GENERATION], NO_RESTORE_GENERATION);
    assert!(!json.to_string().contains(secret), "{json}");
    let cmd =
        build_codex_turn_command(&config, None, None, None, &[]).expect("unsandboxed command");
    let args = collect_args(&cmd);
    assert!(
        args.windows(2).any(|w| w[0] == "-c"
            && w[1]
                == format!(
                    "mcp_servers.lucidos.env_vars=[\"{}\"]",
                    crate::core::subprocess_origin::ENV_AGENT_ORIGIN_TOKEN
                )),
        "got {args:?}"
    );
    assert!(!args.iter().any(|a| a.contains(secret)), "got {args:?}");
}

#[test]
fn ask_user_question_tool_name_matches_server_config() {
    let config = test_config(Path::new("/tmp/wt"));
    let overrides = lucidos_mcp_server_config_overrides(&config.env);
    assert!(overrides
        .iter()
        .any(|o| o.starts_with("mcp_servers.lucidos.")));
    assert!(overrides.iter().any(|o| o.contains("ask_user_question")));
    assert_eq!(
        MCP_ASK_USER_QUESTION_TOOL,
        "mcp__lucidos__ask_user_question"
    );
}

#[test]
fn model_default_sentinel_is_omitted() {
    let config = test_config(Path::new("/tmp/wt"));
    let cmd = build_codex_turn_command(&config, Some("default"), None, None, &[])
        .expect("unsandboxed command");
    assert!(!collect_args(&cmd).iter().any(|a| a == "-m"));

    let cmd = build_codex_turn_command(&config, Some("gpt-5.4-mini"), None, None, &[])
        .expect("unsandboxed command");
    let args = collect_args(&cmd);
    let m_idx = args.iter().position(|a| a == "-m").expect("-m");
    assert_eq!(args[m_idx + 1], "gpt-5.4-mini");
}

#[test]
fn effort_maps_to_model_reasoning_effort_config() {
    let config = test_config(Path::new("/tmp/wt"));
    let cmd = build_codex_turn_command(&config, None, Some("xhigh"), None, &[])
        .expect("unsandboxed command");
    let args = collect_args(&cmd);
    assert!(
        args.windows(2)
            .any(|w| w[0] == "-c" && w[1] == "model_reasoning_effort=\"xhigh\""),
        "effort rides the -c config override; got {:?}",
        args
    );
}

#[test]
fn every_sandbox_writable_root_becomes_an_add_dir() {
    let mut config = test_config(Path::new("/tmp/wt"));
    config.sandbox_writable_roots = vec![PathBuf::from("/repo/.git"), PathBuf::from("/ws/data")];
    let cmd =
        build_codex_turn_command(&config, None, None, None, &[]).expect("unsandboxed command");
    let args = collect_args(&cmd);
    let dirs: Vec<&String> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--add-dir")
        .map(|(i, _)| &args[i + 1])
        .collect();
    assert_eq!(
        dirs,
        vec!["/repo/.git", "/ws/data"],
        "exactly the configured roots, in order; an extra --add-dir is an \
         unreviewed widening of the sandbox"
    );
}

#[test]
fn no_add_dir_when_there_are_no_writable_roots() {
    let config = test_config(Path::new("/tmp/wt"));
    assert!(config.sandbox_writable_roots.is_empty());
    let cmd =
        build_codex_turn_command(&config, None, None, None, &[]).expect("unsandboxed command");
    assert!(!collect_args(&cmd).iter().any(|a| a == "--add-dir"));
}

#[tokio::test]
async fn writable_roots_grant_the_workspace_data_dir_and_nothing_wider() {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(ws.path().join("data/artifacts")).unwrap();
    std::fs::create_dir_all(ws.path().join(".lucidos/worktrees/other")).unwrap();

    let roots = super::super::codex::sandbox_writable_roots(
        &ws.path().join(".lucidos/worktrees/mine"),
        ws.path(),
    )
    .await;

    let expected = std::fs::canonicalize(ws.path().join("data")).unwrap();
    assert_eq!(roots, vec![expected]);
    assert!(
        roots[0].is_absolute(),
        "codex resolves a relative --add-dir against the CHILD's cwd (the \
         worktree), so a non-absolute root opens the hole in the wrong place"
    );
    assert!(
        !roots.contains(&ws.path().to_path_buf()),
        "the workspace ROOT must never be writable — it holds .lucidos/ \
         (engine runtime, logs, gateway registry) and every sibling worktree"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn writable_roots_are_canonicalized_not_taken_verbatim() {
    let real = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(real.path().join("data")).unwrap();
    let link_parent = tempfile::tempdir().unwrap();
    let link = link_parent.path().join("ws-link");
    std::os::unix::fs::symlink(real.path(), &link).unwrap();

    let roots = super::super::codex::sandbox_writable_roots(&link.join("wt"), &link).await;

    assert_eq!(
        roots,
        vec![std::fs::canonicalize(real.path().join("data")).unwrap()]
    );
    assert_ne!(
        roots[0],
        link.join("data"),
        "the verbatim, un-resolved path must not be what reaches the sandbox"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn the_git_root_is_canonicalized_too_not_just_the_data_root() {
    let real = tempfile::tempdir().unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(real.path())
        .status();
    let Ok(status) = init else { return };
    if !status.success() {
        return;
    }
    std::fs::create_dir_all(real.path().join("data")).unwrap();
    let link_parent = tempfile::tempdir().unwrap();
    let link = link_parent.path().join("ws-link");
    std::os::unix::fs::symlink(real.path(), &link).unwrap();

    let roots = super::super::codex::sandbox_writable_roots(&link, &link).await;

    let git_root = std::fs::canonicalize(real.path().join(".git")).unwrap();
    assert!(
        roots.contains(&git_root),
        "expected the canonical git dir {} among {roots:?}",
        git_root.display()
    );
    assert!(
        !roots.iter().any(|r| r.starts_with(&link)),
        "no root may still carry the symlinked path the seatbelt won't match"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_data_symlink_may_relocate_the_tree_but_never_widen_it() {
    let ws = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let wt = ws.path().join("wt");

    std::os::unix::fs::symlink(elsewhere.path(), ws.path().join("data")).unwrap();
    let roots = super::super::codex::sandbox_writable_roots(&wt, ws.path()).await;
    assert_eq!(
        roots,
        vec![std::fs::canonicalize(elsewhere.path()).unwrap()],
        "relocating data/ onto another disk is a supported layout"
    );

    std::fs::remove_file(ws.path().join("data")).unwrap();
    std::os::unix::fs::symlink(ws.path(), ws.path().join("data")).unwrap();
    let roots = super::super::codex::sandbox_writable_roots(&wt, ws.path()).await;
    assert!(
        roots.is_empty(),
        "a data symlink that resolves to the workspace root must be refused, \
         not granted — that is the scope this function promises to withhold"
    );
}

#[tokio::test]
async fn writable_roots_skip_a_missing_data_dir_rather_than_creating_it() {
    let ws = tempfile::tempdir().unwrap();
    let roots = super::super::codex::sandbox_writable_roots(&ws.path().join("wt"), ws.path()).await;
    assert!(roots.is_empty());
    assert!(
        !ws.path().join("data").exists(),
        "spawn must not conjure a data dir — the engine provisions it at boot, \
         so its absence is a signal, not something to paper over"
    );
}

#[test]
fn image_paths_become_i_flags() {
    let config = test_config(Path::new("/tmp/wt"));
    let imgs = vec![PathBuf::from("/tmp/a.png"), PathBuf::from("/tmp/b.jpg")];
    let cmd =
        build_codex_turn_command(&config, None, None, None, &imgs).expect("unsandboxed command");
    let args = collect_args(&cmd);
    let i_positions: Vec<usize> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "-i")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(i_positions.len(), 2);
    assert_eq!(args[i_positions[0] + 1], "/tmp/a.png");
    assert_eq!(args[i_positions[1] + 1], "/tmp/b.jpg");
}

#[test]
fn command_applies_config_env() {
    let config = test_config(Path::new("/tmp/wt"));
    let cmd =
        build_codex_turn_command(&config, None, None, None, &[]).expect("unsandboxed command");
    let envs: std::collections::HashMap<_, _> = cmd
        .as_std()
        .get_envs()
        .filter_map(|(k, v)| v.map(|v| (k.to_owned(), v.to_owned())))
        .collect();
    assert_eq!(
        envs.get(std::ffi::OsStr::new("LUCIDOS_WORKSPACE"))
            .map(|v| v.as_os_str()),
        Some(std::ffi::OsStr::new("/ws")),
        "the Lucidos env contract must reach every per-turn child"
    );
}

#[test]
fn compose_first_turn_prompt_prepends_instructions() {
    let composed = compose_first_turn_prompt(Some("Be careful."), "fix the bug");
    assert!(composed.starts_with("# Session instructions"));
    assert!(composed.contains("Be careful."));
    assert!(composed.ends_with("fix the bug"));

    assert_eq!(
        compose_first_turn_prompt(None, "fix the bug"),
        "fix the bug"
    );
    assert_eq!(compose_first_turn_prompt(Some(""), "x"), "x");
}

fn codex_with_models() -> crate::CodexDriver {
    crate::CodexDriver::new()
        .with_model_registry(crate::llm::model_registry_db::migrated_test_registry())
}

#[test]
fn codex_command_definitions_shape() {
    use crate::runtime::CodingAgentDriver;
    let defs = codex_with_models().command_definitions();
    let arr = defs.as_array().expect("array");
    let subtypes: Vec<&str> = arr.iter().map(|d| d["subtype"].as_str().unwrap()).collect();
    assert_eq!(subtypes, ["set_model", "set_reasoning_effort"]);
    let model_def = &arr[0];
    let options = model_def["params"][0]["options"]
        .as_array()
        .expect("options");
    assert!(
        options.iter().any(|o| o["value"] == "default"),
        "default sentinel must be offered"
    );
    assert!(!options.iter().any(|o| o["value"] == "gpt-5.5"));
    for value in ["gpt-6.2-sol", "gpt-6.3-astra", "gpt-6-luna"] {
        assert!(
            options.iter().any(|o| o["value"] == value),
            "{value} must be in the codex /model picker"
        );
    }

    let effort_options = arr[1]["params"][0]["options"]
        .as_array()
        .expect("effort options");
    assert!(
        effort_options.iter().any(|o| o["value"] == "max"),
        "Max must be in the Codex effort picker"
    );
    assert!(
        effort_options
            .iter()
            .all(|o| o.get("supported_models").is_none()),
        "the matrix is transposed onto the model rows; the wire carries no \
         effort-to-models list"
    );
}

#[test]
fn each_codex_model_row_carries_the_efforts_it_accepts() {
    use crate::runtime::CodingAgentDriver;
    let defs = codex_with_models().command_definitions();
    let options = defs.as_array().expect("array")[0]["params"][0]["options"]
        .as_array()
        .expect("options")
        .clone();
    let efforts_of = |model: &str| -> Vec<String> {
        options
            .iter()
            .find(|o| o["value"] == model)
            .unwrap_or_else(|| panic!("{model} must be offered"))["reasoning_efforts"]
            .as_array()
            .unwrap_or_else(|| panic!("{model} must declare its tiers"))
            .iter()
            .map(|e| e.as_str().expect("tier").to_string())
            .collect()
    };
    for sixer in ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.2-astra"] {
        assert!(
            efforts_of(sixer).contains(&"max".to_string()),
            "{sixer} accepts max"
        );
    }
    assert!(!efforts_of("default").contains(&"max".to_string()));
    assert!(efforts_of("default").contains(&"high".to_string()));
}

#[test]
fn max_requires_a_named_codex_model_with_the_tier() {
    use crate::runtime::CodingAgentDriver;
    let driver = codex_with_models();
    for model in [None, Some(""), Some("default")] {
        assert!(driver.validate_effort(model, Some("max")).is_err());
    }
    assert_eq!(
        driver.validate_effort(Some("gpt-6.3-astra"), Some("max")),
        Ok(Some("max".into()))
    );
}

#[test]
fn codex_persistent_effort_requires_gpt_6_3_astra() {
    use crate::runtime::CodingAgentDriver;
    let driver = codex_with_models();
    let astra = "gpt-6.3-astra";
    let effort = Some("persistent");
    assert_eq!(
        driver.validate_effort(Some(astra), effort),
        Ok(effort.map(str::to_string))
    );
    let models = driver.model_options();
    let offered_on: Vec<_> = models
        .iter()
        .filter(|row| {
            row.reasoning_efforts
                .as_ref()
                .is_some_and(|tiers| tiers.iter().any(|tier| tier == "persistent"))
        })
        .map(|row| row.value.as_str())
        .collect();
    assert_eq!(offered_on, [astra]);
    let options = driver.effort_options();
    let option = options
        .iter()
        .find(|row| row.value == "persistent")
        .unwrap();
    assert_eq!(option.label, "Persistent");
    assert_eq!(
        option.supported_models.as_deref(),
        Some([astra.to_string()].as_slice())
    );
    assert_eq!(validate_codex_effort(Some(astra), effort), effort);
    for model in [
        None,
        Some(""),
        Some("default"),
        Some("gpt-6.2-sol"),
        Some("gpt-6.2-astra"),
        Some("gpt-6-luna"),
    ] {
        let err = driver.validate_effort(model, effort).unwrap_err();
        assert!(err.contains(astra), "{model:?}: {err}");
        assert_eq!(validate_codex_effort(model, effort), None, "{model:?}");
    }
}

#[test]
fn codex_preferences_accept_persistent() {
    use lucidos_core::core::preference_catalog::validate;
    assert_eq!(
        validate(&crate::prefs::REASONING_CODEX.spec, "persistent"),
        Ok(())
    );
    assert_eq!(
        validate(
            &crate::prefs::INTELLIGENCE_LADDER_CODEX.spec,
            "gpt-6.3-astra=persistent"
        ),
        Ok(())
    );
}

#[test]
fn codex_exec_forwards_persistent_only_for_gpt_6_3_astra() {
    let config = test_config(Path::new("/tmp/wt"));
    for (model, forwarded) in [
        (Some("gpt-6.3-astra"), true),
        (Some("gpt-6.2-sol"), false),
        (None, false),
    ] {
        let cmd = build_codex_turn_command(&config, model, Some("persistent"), None, &[])
            .expect("command");
        let args = collect_args(&cmd);
        let effort = args
            .iter()
            .find_map(|arg| arg.strip_prefix("model_reasoning_effort="));
        assert_eq!(effort, forwarded.then_some("\"persistent\""), "{model:?}");
    }
}

#[test]
fn codex_playback_preserves_previously_offered_max_pins() {
    use crate::runtime::CodingAgentDriver;
    let driver = codex_with_models();
    for id in ["gpt-6-sol", "gpt-6-luna"] {
        assert!(driver.validate_effort(Some(id), Some("max")).is_err());
        assert_eq!(validate_codex_effort(Some(id), Some("max")), Some("max"));
    }
    assert_eq!(validate_codex_effort(Some("gpt-5.4"), Some("max")), None);
}

#[test]
fn resolve_codex_binary_prefers_local_bin() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let local_bin = tmp.path().join(".local").join("bin");
    std::fs::create_dir_all(&local_bin).expect("create .local/bin");
    let codex_path = local_bin.join("codex");
    std::fs::write(&codex_path, b"#!/bin/sh\n").expect("write stub");
    let resolved = resolve_codex_binary(Some(tmp.path()), None).unwrap();
    assert_eq!(resolved, codex_path.as_os_str());
}

#[test]
fn resolve_codex_binary_override_wins_over_probes() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let local_bin = tmp.path().join(".local").join("bin");
    std::fs::create_dir_all(&local_bin).expect("create .local/bin");
    std::fs::write(local_bin.join("codex"), b"#!/bin/sh\n").expect("write stub");
    let override_path = tmp.path().join("custom-codex");

    let resolved = resolve_codex_binary(Some(tmp.path()), Some(&override_path)).unwrap();
    assert_eq!(
        resolved,
        override_path.as_os_str(),
        "a configured binary path must win over the probe list"
    );
}

#[test]
fn resolve_codex_binary_falls_back_to_bare_name() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let resolved = resolve_codex_binary(Some(tmp.path()), None).unwrap();
    assert!(!resolved.is_empty());
    assert!(!resolved
        .to_string_lossy()
        .starts_with(&*tmp.path().to_string_lossy()));
}

fn png_attachment() -> crate::engine::types::ChatImage {
    crate::engine::types::ChatImage {
        base64: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4//8/AAX+Av4N70a4AAAAAElFTkSuQmCC".into(),
        mime_type: "image/png".into(),
    }
}

#[tokio::test]
async fn prepare_images_keeps_bytes_and_cleans_up_temp_files() {
    use base64::Engine as _;
    let png = png_attachment();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&png.base64)
        .unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let missing = prepare_images(std::slice::from_ref(&png), None).await;
    assert!(missing.write_error.is_some());
    let prepared = prepare_images(&[png], Some(scratch.path())).await;
    assert_eq!(prepared.paths[0].parent(), Some(scratch.path()));
    assert_eq!(prepared.paths.len(), 1);
    assert!(prepared.paths[0].ends_with(prepared.guards[0].file_name().unwrap()));
    assert_eq!(prepared.paths[0].extension().unwrap(), "png");
    assert_eq!(std::fs::read(&prepared.paths[0]).unwrap(), bytes);
    let path = prepared.paths[0].clone();
    drop(prepared);
    assert!(!path.exists(), "temp files are cleaned up on drop");
}

#[test]
fn prepare_images_does_not_confuse_io_errors_with_unreadable_images() {
    let valid = png_attachment();
    let invalid = crate::engine::types::ChatImage {
        base64: "!!!not-base64!!!".into(),
        ..valid.clone()
    };
    let mut attempts = 0;
    let prepared = fit_and_write_images(vec![invalid, valid], |_| {
        attempts += 1;
        Err("failed to create temp image file: permission denied".into())
    });
    assert_eq!(attempts, 1, "only a decodable image reaches the filesystem");
    assert_eq!(
        prepared.write_error.as_deref(),
        Some("failed to create temp image file: permission denied")
    );
    assert_eq!(prepared.omitted, 2);
}

fn text_input(text: &str) -> AgentInput {
    AgentInput {
        uuid: uuid::Uuid::new_v4(),
        text: text.into(),
        images: Vec::new(),
        defer_on_steer_failure: false,
    }
}

#[tokio::test]
async fn prepare_input_images_drops_input_when_withdrawn_during_preparation() {
    let (_input_tx, mut input_rx) = mpsc::unbounded_channel();
    let (_control_tx, mut control_rx) = mpsc::unbounded_channel();
    let (withdraw_tx, mut withdraw_rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let target = text_input("follow-up");
    let target_uuid = target.uuid;
    let mut queue = VecDeque::from([target]);

    let (_release_tx, release_rx) = tokio::sync::oneshot::channel::<PreparedImages>();
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    withdraw_tx
        .send(WithdrawRequest {
            input_uuid: target_uuid,
            reply: reply_tx,
        })
        .unwrap();

    let outcome = prepare_input_images_with_control(
        target_uuid,
        async move { release_rx.await.unwrap_or_default() },
        &mut input_rx,
        &mut control_rx,
        &mut withdraw_rx,
        &mut queue,
        true,
        &cancel,
    )
    .await;

    assert!(matches!(outcome, ImagePrepOutcome::Withdrawn));
    assert_eq!(reply_rx.await.unwrap(), InputWithdrawal::Withdrawn);
    assert!(queue.is_empty());
}

#[tokio::test]
async fn prepare_input_images_prefers_pending_withdraw_over_ready_preparation() {
    let (_input_tx, mut input_rx) = mpsc::unbounded_channel();
    let (_control_tx, mut control_rx) = mpsc::unbounded_channel();
    let (withdraw_tx, mut withdraw_rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let target = text_input("follow-up");
    let target_uuid = target.uuid;
    let mut queue = VecDeque::from([target]);

    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    withdraw_tx
        .send(WithdrawRequest {
            input_uuid: target_uuid,
            reply: reply_tx,
        })
        .unwrap();

    let outcome = prepare_input_images_with_control(
        target_uuid,
        std::future::ready(PreparedImages::default()),
        &mut input_rx,
        &mut control_rx,
        &mut withdraw_rx,
        &mut queue,
        true,
        &cancel,
    )
    .await;

    assert!(matches!(outcome, ImagePrepOutcome::Withdrawn));
    assert_eq!(reply_rx.await.unwrap(), InputWithdrawal::Withdrawn);
    assert!(queue.is_empty());
}

#[tokio::test]
async fn prepare_input_images_answers_other_withdrawal_without_aborting_active_prep() {
    let (_input_tx, mut input_rx) = mpsc::unbounded_channel();
    let (_control_tx, mut control_rx) = mpsc::unbounded_channel();
    let (withdraw_tx, mut withdraw_rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let first = text_input("first");
    let second = text_input("second");
    let first_uuid = first.uuid;
    let second_uuid = second.uuid;
    let mut queue = VecDeque::from([first, second]);

    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    withdraw_tx
        .send(WithdrawRequest {
            input_uuid: second_uuid,
            reply: reply_tx,
        })
        .unwrap();

    let outcome = prepare_input_images_with_control(
        first_uuid,
        std::future::ready(PreparedImages::default()),
        &mut input_rx,
        &mut control_rx,
        &mut withdraw_rx,
        &mut queue,
        true,
        &cancel,
    )
    .await;

    assert!(matches!(outcome, ImagePrepOutcome::Prepared(_)));
    assert_eq!(reply_rx.await.unwrap(), InputWithdrawal::Withdrawn);
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].uuid, first_uuid);
}

fn spawn_args(workspace: &Path) -> SpawnArgs<'_> {
    use crate::runtime::agent_run_marker::AgentRun;
    SpawnArgs {
        restore_generation: None,
        worktree_path: workspace,
        coding_agent_kind: Default::default(),
        workspace_path: workspace,
        allowed_tools: None,
        system_prompt: None,
        session_context: None,
        resume_session_id: None,
        model: None,
        reasoning_effort: None,
        thread_id: uuid::Uuid::new_v4(),
        spawning_event_id: None,
        repo_name: None,
        interactive: false,
        build_slot_class: lucidos_build_slot::SlotClass::Ordinary,
        user_env_vars: &[],
        account_pin: None,
        binary_override: None,
        permission_mode: None,
        additional_directories: &[],
        auto_compact: None,
        keep_alive: false,
        agent_run: AgentRun::unrecorded(),
        sandbox: crate::runtime::agent_sandbox::Sandbox::unsandboxed(),
        read_only_review: false,
        approved_billing_provider: None,
    }
}

#[tokio::test]
async fn codex_review_refuses_before_loading_any_profile_or_binary() {
    let workspace = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let user_env = [("OPENAI_API_KEY".into(), "synthetic-key".into())];
    let mut args = spawn_args(workspace.path());
    args.read_only_review = true;
    args.binary_override = Some("/nonexistent/codex");
    args.user_env_vars = &user_env;
    let err = match CodexRuntime.spawn(args, CancellationToken::new()).await {
        Err(err) => err,
        Ok(_) => panic!("review must not start with an API key fallback"),
    };
    assert!(err.is::<AgentStartFailure>());
    assert_eq!(err.to_string(), CODEX_REVIEW_UNAVAILABLE);
    assert_eq!(std::fs::read_dir(workspace.path()).unwrap().count(), 0);
}

#[test]
fn the_baked_env_compiles_without_the_shared_sccache_daemon() {
    let workspace = tempfile::TempDir::new().expect("tempdir");
    let args = spawn_args(workspace.path());
    let (env, _) = baked_lucidos_env(&args, None, &args.sandbox);
    let value_of = |name: &str| {
        env.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.to_string_lossy().into_owned())
    };
    assert_eq!(value_of("RUSTC_WRAPPER").as_deref(), Some(""));
    for name in ["SCCACHE_SERVER_PORT", "SCCACHE_DIR", "SCCACHE_CACHE_SIZE"] {
        assert_eq!(value_of(name), None, "{name} reached a sandboxed agent");
    }
}
