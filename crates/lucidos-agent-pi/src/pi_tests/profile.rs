use super::*;
use crate::llm::model_registry_db::migrated_test_registry;
use crate::models::pi_model_options;

const API_V1_ORIGIN: &str = "http://127.0.0.1:4100/api/v1";

struct Fixture {
    managed: tempfile::TempDir,
    workspace: tempfile::TempDir,
    thread_id: Uuid,
    registry: ModelRegistry,
    configured: Vec<ProviderKind>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_registry(migrated_test_registry(), ProviderKind::ALL.to_vec())
    }

    fn with_registry(registry: ModelRegistry, configured: Vec<ProviderKind>) -> Self {
        Self {
            managed: tempfile::tempdir().unwrap(),
            workspace: tempfile::tempdir().unwrap(),
            thread_id: Uuid::new_v4(),
            registry,
            configured,
        }
    }

    fn write(&self, key: &str, system_prompt: Option<&str>) -> PiProfile {
        self.write_for(None, key, system_prompt)
    }

    fn write_for(&self, copy: Option<Uuid>, key: &str, system_prompt: Option<&str>) -> PiProfile {
        std::fs::create_dir_all(self.workspace.path().join(".lucidos")).unwrap();
        write_profile(&ProfileInputs {
            managed_root: self.managed.path(),
            workspace: self.workspace.path(),
            thread_id: self.thread_id,
            copy,
            state_dir_override: None,
            api_v1_origin: API_V1_ORIGIN,
            key,
            system_prompt,
            model_registry: &self.registry,
            configured_providers: &self.configured,
            pinned_model: None,
        })
        .unwrap()
    }

    fn scratch(&self) -> PathBuf {
        self.workspace
            .path()
            .join(PI_SESSIONS_SUBPATH)
            .join(self.thread_id.to_string())
            .join("scratch")
    }
}

fn os(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    pairs
        .iter()
        .map(|(name, value)| (name.into(), value.into()))
        .collect()
}

fn value_of<'a>(env: &'a PiEnv, name: &str) -> Option<&'a str> {
    env.set
        .iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.to_str())
}

mod guard_tests {
    use super::LOCKDOWN_ARGS;

    #[test]
    fn the_lockdown_arguments_are_the_ones_the_contract_suite_proves() {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/pi-contract/pi-rpc.mjs");
        let source = std::fs::read_to_string(script).unwrap();
        let list = source
            .split_once("export const LOCKDOWN_ARGS = [")
            .and_then(|(_, rest)| rest.split_once("];"))
            .map(|(list, _)| list)
            .expect("pi-rpc.mjs no longer exports LOCKDOWN_ARGS as a literal list");
        let proven: Vec<&str> = list
            .split(',')
            .map(|item| item.trim().trim_matches('\''))
            .filter(|item| !item.is_empty())
            .collect();
        assert_eq!(proven, LOCKDOWN_ARGS);
    }
}

#[test]
fn the_model_file_names_only_the_engine_routes_and_the_session_key() {
    let f = Fixture::new();
    let profile = f.write("key-one", None);
    let models: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(profile.agent_dir.join("models.json")).unwrap(),
    )
    .unwrap();
    let providers = models["providers"].as_object().unwrap();
    assert_eq!(providers.len(), 4);
    let vertex = &providers["google-vertex"];
    assert_eq!(vertex["baseUrl"], format!("{API_V1_ORIGIN}{VERTEX_ROUTE}"));
    assert_eq!(vertex["api"], "google-vertex");
    assert_eq!(vertex["apiKey"], "key-one");
    let vertex_models = vertex["models"].as_array().unwrap();
    assert!(!vertex_models.is_empty());
    assert!(
        vertex_models
            .iter()
            .all(|m| m["id"].as_str().is_some_and(|id| id.starts_with("gemini-"))),
        "google-vertex must list only Vertex Gemini models, got: {vertex_models:?}"
    );
    for (id, api, route) in [
        ("lucidos-anthropic", "anthropic-messages", ANTHROPIC_ROUTE),
        (
            "lucidos-openai-responses",
            "openai-responses",
            OPENAI_RESPONSES_ROUTE,
        ),
        (
            "lucidos-openai-completions",
            "openai-completions",
            OPENAI_COMPLETIONS_ROUTE,
        ),
    ] {
        let entry = &providers[id];
        assert_eq!(entry["baseUrl"], format!("{API_V1_ORIGIN}{route}"));
        assert_eq!(entry["api"], api);
        assert_eq!(entry["apiKey"], "key-one");
        let list = entry["models"].as_array().unwrap();
        assert_eq!(list.len(), pi_model_options(&f.registry).len());
    }
    assert!(profile
        .agent_dir
        .starts_with(f.managed.path().join(PROFILES_DIR)));
    assert!(profile.gate_path.starts_with(f.managed.path()));
    assert!(profile
        .session_dir
        .starts_with(f.workspace.path().join(PI_SESSIONS_SUBPATH)));
}

#[test]
fn adaptive_claude_models_declare_adaptive_thinking_compat_and_thinking_levels() {
    let f = Fixture::new();
    let profile = f.write("key-one", None);
    let models: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(profile.agent_dir.join("models.json")).unwrap(),
    )
    .unwrap();

    let anthropic_models = models["providers"]["lucidos-anthropic"]["models"]
        .as_array()
        .unwrap();
    fn find<'a>(list: &'a [serde_json::Value], id: &str) -> &'a serde_json::Value {
        list.iter()
            .find(|m| m["id"] == id)
            .unwrap_or_else(|| panic!("missing model {id}"))
    }

    for id in [
        "claude-opus-5-6",
        "claude-sonnet-5-6",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-fable-5-2",
        "claude-haiku-5-5",
    ] {
        let model = find(anthropic_models, id);
        assert_eq!(model["compat"]["forceAdaptiveThinking"], true, "{id}");
        assert_eq!(model["compat"]["supportsTemperature"], false, "{id}");
        assert_eq!(model["maxTokens"], 128_000, "{id}");
        assert_eq!(model["thinkingLevelMap"]["xhigh"], "xhigh", "{id}");
    }

    for always_on in [
        "claude-opus-5-6",
        "claude-sonnet-5-6",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-fable-5-2",
    ] {
        let model = find(anthropic_models, always_on);
        assert!(
            model["thinkingLevelMap"]["off"].is_null(),
            "{always_on} must disable off"
        );
        assert!(
            model["thinkingLevelMap"]["minimal"].is_null(),
            "{always_on} must disable minimal"
        );
    }

    let haiku = find(anthropic_models, "claude-haiku-5-5");
    assert!(
        haiku["thinkingLevelMap"].get("off").is_none(),
        "haiku 5.5 allows thinking off"
    );

    let responses_models = models["providers"]["lucidos-openai-responses"]["models"]
        .as_array()
        .unwrap();
    let opus_responses = find(responses_models, "claude-opus-5-5");
    assert!(
        opus_responses.get("compat").is_none(),
        "lucidos-openai-responses must not carry anthropic-only compat"
    );
    let gpt_responses = find(responses_models, "gpt-6.2-sol");
    assert_eq!(gpt_responses["thinkingLevelMap"]["xhigh"], "xhigh");

    let completions_models = models["providers"]["lucidos-openai-completions"]["models"]
        .as_array()
        .unwrap();
    for id in ["claude-opus-5-5", "gpt-6.2-sol"] {
        let model = find(completions_models, id);
        assert!(
            model.get("compat").is_none(),
            "lucidos-openai-completions must not carry anthropic-only compat ({id})"
        );
        assert!(
            model.get("thinkingLevelMap").is_none(),
            "lucidos-openai-completions must not opt xhigh in ({id})"
        );
        assert_eq!(model["maxTokens"], 16_384, "{id}");
    }

    for list in [completions_models, responses_models] {
        assert_eq!(find(list, "gemini-4-neon")["maxTokens"], 65_536);
        assert_eq!(find(list, "gemini-4-hydrogen")["maxTokens"], 65_536);
        assert!(list.iter().all(|model| model["id"] != "gemini-4-argon"));
        assert_eq!(find(list, "gemini-4-carbon")["maxTokens"], 32_768);
    }
}

#[test]
fn vertex_profile_filters_out_vertex_claude_and_sets_gemini_thinking_levels() {
    let f = Fixture::new();
    let profile = f.write("key-one", None);
    let models: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(profile.agent_dir.join("models.json")).unwrap(),
    )
    .unwrap();
    let vertex_models = models["providers"]["google-vertex"]["models"]
        .as_array()
        .unwrap();
    let ids: Vec<&str> = vertex_models
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(ids.contains(&"gemini-4-hydrogen"), "{ids:?}");
    assert!(ids.contains(&"gemini-4-neon"), "{ids:?}");
    assert!(ids.contains(&"gemini-4-carbon"), "{ids:?}");
    assert!(
        !ids.iter().any(|id| id.starts_with("claude-")),
        "Vertex Claude models must not appear under google-vertex: {ids:?}"
    );

    let find = |id: &str| {
        vertex_models
            .iter()
            .find(|m| m["id"] == id)
            .unwrap_or_else(|| panic!("missing vertex model {id}"))
    };
    for id in ["gemini-4-neon", "gemini-4-hydrogen"] {
        let m = find(id);
        assert_eq!(m["maxTokens"], 65_536, "{id}");
        assert!(m["thinkingLevelMap"]["off"].is_null(), "{id}");
        assert!(m["thinkingLevelMap"]["minimal"].is_null(), "{id}");
        assert_eq!(m["thinkingLevelMap"]["xhigh"], "xhigh", "{id}");
    }
    let carbon = find("gemini-4-carbon");
    assert_eq!(carbon["maxTokens"], 32_768);
    assert!(carbon["thinkingLevelMap"]["off"].is_null());
    assert!(carbon["thinkingLevelMap"]["minimal"].is_null());
    assert!(carbon["thinkingLevelMap"].get("xhigh").is_none());
}

#[test]
fn openai_completions_xhigh_follows_resolved_provider_route() {
    let registry = migrated_test_registry();

    // Copilot configured: gemini-4-hydrogen and gemini-4-neon resolve to GitHubCopilot and get xhigh.
    let copilot_fixture =
        Fixture::with_registry(registry.clone(), vec![ProviderKind::GitHubCopilot]);
    let copilot_profile = copilot_fixture.write("key-copilot", None);
    let copilot_models: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(copilot_profile.agent_dir.join("models.json")).unwrap(),
    )
    .unwrap();
    let copilot_completions = copilot_models["providers"]["lucidos-openai-completions"]["models"]
        .as_array()
        .unwrap();
    for id in ["gemini-4-hydrogen", "gemini-4-neon"] {
        let entry = copilot_completions
            .iter()
            .find(|m| m["id"] == id)
            .unwrap_or_else(|| panic!("missing {id}"));
        assert_eq!(
            entry["thinkingLevelMap"]["xhigh"], "xhigh",
            "Copilot route for {id} must enable xhigh"
        );
    }

    // OpenRouter only: gemini-4-hydrogen resolves to OpenRouter (low..high) and must NOT enable xhigh.
    let openrouter_fixture = Fixture::with_registry(registry, vec![ProviderKind::OpenRouter]);
    let openrouter_profile = openrouter_fixture.write("key-openrouter", None);
    let openrouter_models: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(openrouter_profile.agent_dir.join("models.json")).unwrap(),
    )
    .unwrap();
    let openrouter_completions = openrouter_models["providers"]["lucidos-openai-completions"]
        ["models"]
        .as_array()
        .unwrap();
    for id in ["gemini-4-hydrogen", "gemini-4-neon"] {
        let entry = openrouter_completions
            .iter()
            .find(|m| m["id"] == id)
            .unwrap_or_else(|| panic!("missing {id}"));
        assert!(
            entry.get("thinkingLevelMap").is_none(),
            "OpenRouter route for {id} must not enable xhigh: {entry}"
        );
    }
}

#[cfg(unix)]
#[test]
fn the_key_file_is_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let profile = f.write("key-one", None);
    let mode = std::fs::metadata(profile.agent_dir.join("models.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[cfg(unix)]
#[test]
fn the_credential_file_links_to_scratch_and_is_emptied_before_each_spawn() {
    let f = Fixture::new();
    let profile = f.write("key-one", None);
    let link = profile.agent_dir.join(CREDENTIAL_FILE);
    let credentials = f.scratch().join(CREDENTIAL_FILE);
    assert_eq!(std::fs::read_link(&link).unwrap(), credentials);

    let planted = format!(r#"{{"{PROVIDER}":{{"key":"planted"}}}}"#);
    std::fs::write(&credentials, planted).unwrap();
    let again = f.write("key-two", None);
    assert_eq!(std::fs::read_to_string(&credentials).unwrap(), "{}");
    let models = std::fs::read_to_string(again.agent_dir.join("models.json")).unwrap();
    assert!(models.contains("key-two") && !models.contains("key-one"));
}

#[cfg(unix)]
#[test]
fn a_link_the_agent_planted_is_removed_and_never_written_through() {
    let f = Fixture::new();
    f.write("key-one", None);
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("victim");
    std::fs::write(&victim, "keep me").unwrap();

    let credentials = f.scratch().join(CREDENTIAL_FILE);
    std::fs::remove_file(&credentials).unwrap();
    std::os::unix::fs::symlink(&victim, &credentials).unwrap();
    f.write("key-two", None);
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");

    std::fs::remove_dir_all(f.scratch()).unwrap();
    std::os::unix::fs::symlink(outside.path(), f.scratch()).unwrap();
    f.write("key-three", None);
    assert!(!outside.path().join(CREDENTIAL_FILE).exists());
    assert!(std::fs::symlink_metadata(f.scratch()).unwrap().is_dir());
}

#[test]
fn the_system_prompt_file_follows_the_spawn() {
    let f = Fixture::new();
    let with = f.write("key", Some("LUCIDOS PROMPT"));
    let path = with.system_prompt.expect("a prompt file");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "LUCIDOS PROMPT");

    let without = f.write("key", None);
    assert!(without.system_prompt.is_none());
    assert!(!path.exists(), "a past spawn's prompt must not outlive it");
}

#[test]
fn the_arguments_lock_pi_down_then_name_the_profile_and_the_model() {
    let f = Fixture::new();
    let profile = f.write("key", Some("prompt"));
    let fresh = argv(&ArgvInputs {
        profile: &profile,
        wire_family: PiWireFamily::Vertex,
        model: "gemini-4-neon",
        reasoning_effort: None,
        session: SessionArgs::Own {
            resume_session_id: None,
            skills_dir: None,
        },
        read_only_review: false,
    });
    let text: Vec<String> = fresh
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(text[..LOCKDOWN_ARGS.len()], LOCKDOWN_ARGS);
    let rest: Vec<&str> = text[LOCKDOWN_ARGS.len()..]
        .iter()
        .map(String::as_str)
        .collect();
    let model = format!("{PROVIDER}/gemini-4-neon");
    assert_eq!(
        rest,
        [
            "--agent-dir",
            profile.agent_dir.to_str().unwrap(),
            "--session-dir",
            profile.session_dir.to_str().unwrap(),
            "--extension",
            profile.gate_path.to_str().unwrap(),
            "--model",
            model.as_str(),
            "--append-system-prompt",
            profile.system_prompt.as_ref().unwrap().to_str().unwrap(),
        ]
    );

    let effort = crate::models::pi_effort_vocabulary()
        .first()
        .copied()
        .expect("Pi offers an effort");
    let resumed = argv(&ArgvInputs {
        profile: &profile,
        wire_family: PiWireFamily::Vertex,
        model: "gemini-4-neon",
        reasoning_effort: Some(effort),
        session: SessionArgs::Own {
            resume_session_id: Some("session-a"),
            skills_dir: None,
        },
        read_only_review: false,
    });
    let tail: Vec<String> = resumed[fresh.len() - 2..]
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        tail,
        [
            "--thinking",
            effort,
            "--append-system-prompt",
            profile.system_prompt.as_ref().unwrap().to_str().unwrap(),
            "--session-id",
            "session-a",
        ]
    );

    let with_skills = argv(&ArgvInputs {
        profile: &profile,
        wire_family: PiWireFamily::Anthropic,
        model: "claude-opus-5-5",
        reasoning_effort: None,
        session: SessionArgs::Own {
            resume_session_id: None,
            skills_dir: Some(Path::new("/worktree/.claude/skills")),
        },
        read_only_review: false,
    });
    let at = with_skills
        .iter()
        .position(|arg| arg == "--skill")
        .expect("the skills folder is named");
    assert_eq!(with_skills[at + 1], "/worktree/.claude/skills");
    let model_at = with_skills
        .iter()
        .position(|arg| arg == "--model")
        .expect("--model flag is present");
    assert_eq!(
        with_skills[model_at + 1],
        "lucidos-anthropic/claude-opus-5-5"
    );
}

#[test]
fn a_copy_forks_the_session_file_with_every_tool_off_and_no_skills() {
    let f = Fixture::new();
    let profile = f.write_for(Some(Uuid::new_v4()), "key", None);
    let copy = argv(&ArgvInputs {
        profile: &profile,
        wire_family: PiWireFamily::Vertex,
        model: "gemini-4-neon",
        reasoning_effort: None,
        session: SessionArgs::Copy {
            source: Path::new("/sessions/1_session-a.jsonl"),
        },
        read_only_review: false,
    });
    let tail: Vec<String> = copy[copy.len() - 3..]
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        tail,
        ["--fork", "/sessions/1_session-a.jsonl", NO_TOOLS_ARG]
    );
    assert!(!copy
        .iter()
        .any(|arg| arg == "--skill" || arg == "--session-id"));
}

#[test]
fn a_copy_gets_folders_of_its_own_and_leaves_its_session_alone() {
    let f = Fixture::new();
    let own = f.write("session-key", None);
    std::fs::write(own.session_dir.join("1_session-a.jsonl"), "history").unwrap();
    let own_models = std::fs::read(own.agent_dir.join("models.json")).unwrap();

    let copy = f.write_for(Some(Uuid::new_v4()), "copy-key", None);
    for (mine, theirs) in [
        (&copy.dir, &own.dir),
        (&copy.agent_dir, &own.agent_dir),
        (&copy.session_dir, &own.session_dir),
        (&copy.state_dir, &own.state_dir),
    ] {
        assert_ne!(mine, theirs);
    }
    assert!(copy.dir.starts_with(f.managed.path().join(PROFILES_DIR)));
    assert!(copy.state_dir.starts_with(&own.state_dir));
    assert_eq!(
        std::fs::read(own.agent_dir.join("models.json")).unwrap(),
        own_models,
        "the session's key file changed under a running pi"
    );

    copy.remove();
    assert!(!copy.dir.exists() && !copy.state_dir.exists());
    assert_eq!(
        std::fs::read_to_string(own.session_dir.join("1_session-a.jsonl")).unwrap(),
        "history"
    );
    assert!(own.dir.exists());
}

#[test]
fn the_session_file_is_found_by_the_id_pi_ends_its_name_with() {
    let f = Fixture::new();
    let own = f.write("key", None);
    let find = |id: &str| session_file(f.workspace.path(), f.thread_id, id).unwrap();
    assert_eq!(find("session-a"), None);
    std::fs::write(own.session_dir.join("1T2Z_other_session-a.jsonl"), "").unwrap();
    std::fs::write(own.session_dir.join("1T2Z_session-a.jsonl"), "").unwrap();
    assert_eq!(
        find("session-a"),
        Some(own.session_dir.join("1T2Z_session-a.jsonl"))
    );
}

#[test]
fn no_provider_credential_variable_reaches_pi() {
    let session = PiEnv {
        set: os(&[
            ("GOOGLE_API_KEY", "user-key"),
            ("COPILOT_GITHUB_TOKEN", "ghu_secret"),
            ("ANTHROPIC_API_KEY", "sk-ant-secret"),
            ("OPENAI_API_KEY", "sk-openai-secret"),
            ("OPENROUTER_API_KEY", "sk-or-secret"),
            ("XAI_API_KEY", "xai-secret"),
            ("LUCIDOS_WORKSPACE", "/home/u/ws"),
        ]),
        removed: vec!["LUCIDOS_SESSION_KIND".into()],
    };
    let inherited = os(&[
        ("GOOGLE_APPLICATION_CREDENTIALS", "/home/u/adc.json"),
        ("GEMINI_API_KEY", "k"),
        ("VERTEX_LOCATION", "eu"),
        ("GCLOUD_PROJECT", "p"),
        ("ANTHROPIC_BASE_URL", "https://example.test"),
        ("OPENAI_BASE_URL", "https://example.test"),
        ("COPILOT_GITHUB_TOKEN", "ghu_inherited"),
        ("HOME", "/home/u"),
    ]);
    let env = pi_env(
        session,
        &inherited,
        "[\"lucidos\",\"pi-gate\"]",
        "nonce-1",
        false,
    );

    for name in [
        "GOOGLE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GEMINI_API_KEY",
        "VERTEX_LOCATION",
        "GCLOUD_PROJECT",
        "COPILOT_GITHUB_TOKEN",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_BASE_URL",
        "OPENAI_API_KEY",
        "OPENAI_BASE_URL",
        "OPENROUTER_API_KEY",
        "XAI_API_KEY",
    ] {
        assert!(value_of(&env, name).is_none(), "{name} is still set");
        assert!(env.removed.contains(&name.into()), "{name} is not removed");
    }
    assert!(!env.removed.contains(&"HOME".into()));
    assert!(env.removed.contains(&"LUCIDOS_SESSION_KIND".into()));
    assert_eq!(value_of(&env, "LUCIDOS_WORKSPACE"), Some("/home/u/ws"));
    assert_eq!(value_of(&env, "PI_OFFLINE"), Some("1"));
    assert_eq!(
        value_of(&env, GATE_COMMAND_ENV),
        Some("[\"lucidos\",\"pi-gate\"]")
    );
    assert_eq!(value_of(&env, GATE_NONCE_ENV), Some("nonce-1"));
    assert!(env
        .removed
        .contains(&lucidos_pi_tools::READ_ONLY_REVIEW_ENV.into()));
}

#[test]
fn the_engine_route_is_never_sent_through_a_proxy() {
    let bare = pi_env(
        PiEnv {
            set: Vec::new(),
            removed: Vec::new(),
        },
        &[],
        "gate",
        "nonce",
        false,
    );
    assert_eq!(value_of(&bare, "NO_PROXY"), Some(LOOPBACK_HOST));
    assert_eq!(value_of(&bare, "no_proxy"), Some(LOOPBACK_HOST));

    let listed = format!("internal.test, {LOOPBACK_HOST}");
    let merged = pi_env(
        PiEnv {
            set: os(&[("no_proxy", listed.as_str())]),
            removed: Vec::new(),
        },
        &os(&[("NO_PROXY", "example.test")]),
        "gate",
        "nonce",
        false,
    );
    let every_host = format!("example.test,internal.test,{LOOPBACK_HOST}");
    assert_eq!(value_of(&merged, "NO_PROXY"), Some(every_host.as_str()));
    assert_eq!(value_of(&merged, "no_proxy"), value_of(&merged, "NO_PROXY"));
}

#[test]
fn read_only_review_restricts_pi_tools() {
    let f = Fixture::new();
    let profile = f.write("key", None);
    let args = argv(&ArgvInputs {
        profile: &profile,
        wire_family: PiWireFamily::Vertex,
        model: "gemini-4-neon",
        reasoning_effort: Some("high"),
        session: SessionArgs::Own {
            resume_session_id: None,
            skills_dir: None,
        },
        read_only_review: true,
    });
    let at = args
        .iter()
        .position(|a| a == "--tools")
        .expect("read_only_review must pass --tools");
    assert_eq!(
        args[at + 1].to_string_lossy(),
        format!("read,bash,{}", lucidos_pi_tools::SUBMIT_REVIEW_VERDICT_TOOL)
    );

    let review_env = pi_env(
        PiEnv {
            set: Vec::new(),
            removed: Vec::new(),
        },
        &[],
        "gate",
        "nonce",
        true,
    );
    assert_eq!(
        value_of(&review_env, lucidos_pi_tools::READ_ONLY_REVIEW_ENV),
        Some("1")
    );

    let copy_args = argv(&ArgvInputs {
        profile: &profile,
        wire_family: PiWireFamily::Vertex,
        model: "gemini-4-neon",
        reasoning_effort: Some("high"),
        session: SessionArgs::Copy {
            source: &f.workspace.path().join("session.jsonl"),
        },
        read_only_review: true,
    });
    assert!(
        !copy_args.iter().any(|a| a == "--tools"),
        "SessionArgs::Copy passes --no-tools and must not also pass --tools"
    );
}

#[test]
fn review_state_dir_override_keeps_sessions_and_scratch_in_private_dir() {
    let f = Fixture::new();
    let private = tempfile::tempdir().unwrap();
    let profile = write_profile(&ProfileInputs {
        managed_root: f.managed.path(),
        workspace: f.workspace.path(),
        thread_id: f.thread_id,
        copy: None,
        state_dir_override: Some(private.path()),
        api_v1_origin: API_V1_ORIGIN,
        key: "key",
        system_prompt: None,
        model_registry: &f.registry,
        configured_providers: &f.configured,
        pinned_model: None,
    })
    .unwrap();
    let canonical = private.path().canonicalize().unwrap();
    assert_eq!(profile.state_dir, canonical);
    assert_eq!(profile.session_dir, canonical.join("sessions"));
    assert!(canonical.join("scratch/auth.json").exists());
    assert!(!f.workspace.path().join(PI_SESSIONS_SUBPATH).exists());
}

#[test]
fn custom_models_inherit_context_window_from_model_registry() {
    use crate::llm::model_registry::{ModelRouting, RouteEntry};
    use std::collections::HashMap;
    use std::sync::{Arc, RwLock};

    let mut map = HashMap::new();
    map.insert(
        "gemini-4-neon".to_string(),
        ModelRouting {
            is_builtin: true,
            enabled: true,
            routes: vec![
                RouteEntry {
                    provider: ProviderKind::GitHubCopilot,
                    wire_id: "gemini-4-neon".to_string(),
                    context_window: Some(1_048_576),
                },
                RouteEntry {
                    provider: ProviderKind::Vertex,
                    wire_id: "gemini-4-neon".to_string(),
                    context_window: Some(500_000),
                },
            ],
            ..ModelRouting::default()
        },
    );
    let registry = Arc::new(RwLock::new(map));

    let copilot_only = Fixture::with_registry(registry.clone(), vec![ProviderKind::GitHubCopilot]);
    let profile = copilot_only.write("key-one", None);
    let models: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(profile.agent_dir.join("models.json")).unwrap(),
    )
    .unwrap();
    for provider in [
        "lucidos-anthropic",
        "lucidos-openai-responses",
        "lucidos-openai-completions",
    ] {
        let list = models["providers"][provider]["models"].as_array().unwrap();
        let entry = list
            .iter()
            .find(|m| m["id"] == "gemini-4-neon")
            .expect("gemini-4-neon entry");
        assert_eq!(
            entry["contextWindow"], 1_048_576,
            "{provider} must carry the configured route's real contextWindow"
        );
    }

    let vertex_only = Fixture::with_registry(registry, vec![ProviderKind::Vertex]);
    let profile = vertex_only.write("key-two", None);
    let models: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(profile.agent_dir.join("models.json")).unwrap(),
    )
    .unwrap();
    let list = models["providers"]["lucidos-openai-completions"]["models"]
        .as_array()
        .unwrap();
    let entry = list
        .iter()
        .find(|m| m["id"] == "gemini-4-neon")
        .expect("gemini-4-neon entry");
    assert_eq!(entry["contextWindow"], 500_000);
}

#[tokio::test]
async fn profile_models_json_carries_every_pi_models_real_context_window() {
    let (pool, db_name) = lucidos_core::test_support::setup_test_db().await;
    let registry = model_registry::empty();
    model_registry::reload(&registry, &pool).await;

    let f = Fixture::with_registry(registry.clone(), ProviderKind::ALL.to_vec());
    let profile = f.write("key-db", None);
    let models: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(profile.agent_dir.join("models.json")).unwrap(),
    )
    .unwrap();

    for opt in pi_model_options(&registry).iter() {
        let route = model_registry::resolve_route(&registry, &opt.value, None, |_| true)
            .unwrap_or_else(|e| {
                panic!(
                    "Pi menu model '{}' must exist in the seeded models table: {e:?}",
                    opt.value
                )
            });
        let expected = opt.context_window.unwrap_or_else(|| {
            model_registry::context_window_for(&registry, &opt.value, None, |_| true)
        });
        assert!(
            route.context_window.is_some() || expected > 200_000,
            "Pi menu model '{}' has no declared context_window and falls back to {expected}",
            opt.value
        );
        for provider in [
            "lucidos-anthropic",
            "lucidos-openai-responses",
            "lucidos-openai-completions",
        ] {
            let list = models["providers"][provider]["models"].as_array().unwrap();
            let entry = list
                .iter()
                .find(|m| m["id"] == opt.value)
                .unwrap_or_else(|| panic!("missing {} in {provider}", opt.value));
            assert_eq!(
                entry["contextWindow"].as_u64(),
                Some(expected as u64),
                "{provider}/{} must match model_registry::context_window_for",
                opt.value
            );
        }
    }

    let completions = models["providers"]["lucidos-openai-completions"]["models"]
        .as_array()
        .unwrap();
    let window_of = |id: &str| {
        completions.iter().find(|m| m["id"] == id).unwrap()["contextWindow"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(window_of("gemini-4-neon"), 1_048_576);
    assert_eq!(window_of("claude-opus-5-5"), 1_000_000);
    assert_eq!(window_of("gpt-6.2-sol"), 1_050_000);
    assert_eq!(window_of("grok-4.6"), 500_000);
    assert_eq!(window_of("laguna-s-2.1-free"), 256_000);
    assert_eq!(window_of("z-ai/glm-5.2"), 1_048_576);

    pool.close().await;
    lucidos_core::test_support::teardown_test_db(&db_name).await;
}

#[test]
fn custom_models_thinking_level_map_reflects_configured_route_xhigh_support() {
    let registry = migrated_test_registry();

    // OpenRouter-only: no custom loopback route supports xhigh.
    let or_fixture = Fixture::with_registry(registry.clone(), vec![ProviderKind::OpenRouter]);
    let or_profile = or_fixture.write("key-or", None);
    let or_models: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(or_profile.agent_dir.join("models.json")).unwrap(),
    )
    .unwrap();
    for provider in [
        "lucidos-anthropic",
        "lucidos-openai-responses",
        "lucidos-openai-completions",
    ] {
        let list = or_models["providers"][provider]["models"]
            .as_array()
            .unwrap();
        for id in ["claude-opus-5-5", "gpt-6.2-sol", "gemini-4-neon"] {
            let entry = list.iter().find(|m| m["id"] == id).unwrap();
            assert!(
                entry
                    .get("thinkingLevelMap")
                    .and_then(|m| m.get("xhigh"))
                    .is_none(),
                "{provider}/{id} on OpenRouter-only must not declare xhigh in thinkingLevelMap"
            );
        }
    }
    // Without a configured Vertex route, google-vertex never opts a model into xhigh.
    for entry in or_models["providers"]["google-vertex"]["models"]
        .as_array()
        .unwrap()
    {
        assert!(
            entry
                .get("thinkingLevelMap")
                .and_then(|m| m.get("xhigh"))
                .is_none(),
            "google-vertex on OpenRouter-only must not declare xhigh: {entry}"
        );
    }

    // GitHubCopilot: gemini-4-neon on lucidos-openai-completions supports xhigh,
    // claude-opus-5-5 on lucidos-anthropic supports xhigh, gpt-6.2-sol on
    // lucidos-openai-responses supports xhigh.
    let gh_fixture = Fixture::with_registry(registry, vec![ProviderKind::GitHubCopilot]);
    let gh_profile = gh_fixture.write("key-gh", None);
    let gh_models: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(gh_profile.agent_dir.join("models.json")).unwrap(),
    )
    .unwrap();
    let find_xhigh = |provider: &str, id: &str| {
        gh_models["providers"][provider]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap()
            .get("thinkingLevelMap")
            .and_then(|m| m.get("xhigh"))
            .and_then(|v| v.as_str())
    };
    assert_eq!(
        find_xhigh("lucidos-openai-completions", "gemini-4-neon"),
        Some("xhigh")
    );
    assert_eq!(
        find_xhigh("lucidos-anthropic", "claude-opus-5-5"),
        Some("xhigh")
    );
    assert_eq!(
        find_xhigh("lucidos-openai-responses", "gpt-6.2-sol"),
        Some("xhigh")
    );
}
