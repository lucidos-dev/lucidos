use super::*;
use lucidos_core::core::agent_sandbox::SANDBOXED_ENV;
use lucidos_core::core::event_hooks::{
    PendingEvent, DEFAULT_TIMEOUT_SECS, HOOKS_DIR, HOOK_DEFINITION_FILE, TIMEOUT_CEILING_SECS,
};
use lucidos_core::core::{DATA_DIR, LUCIDOS_DATABASE_URL};
use lucidos_engine::runtime::agent_sandbox::Sandbox;
use lucidos_engine::runtime::PythonBackend;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Instant;

const SLUG: &str = "gate";
const ALLOW: &str = r#"echo '{"answer": "allow"}'"#;

struct TestPythonBackend {
    python_bin: PathBuf,
}

impl TestPythonBackend {
    fn system() -> Self {
        let output = std::process::Command::new("which")
            .arg("python3")
            .output()
            .expect("locate python3");
        assert!(
            output.status.success(),
            "python3 must be on PATH for hook tests"
        );
        let python_bin = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        Self { python_bin }
    }
}

#[async_trait::async_trait]
impl PythonBackend for TestPythonBackend {
    fn python_bin(&self) -> &Path {
        &self.python_bin
    }

    async fn ensure_venv(&self, _sandbox: &Sandbox) -> Result<(), String> {
        Ok(())
    }

    async fn ensure_packages(&self, _sandbox: &Sandbox, _packages: &[&str]) -> Result<(), String> {
        Ok(())
    }

    async fn execute_file_with_env(
        &self,
        _sandbox: &Sandbox,
        _script_path: &Path,
        _env_vars: Vec<(String, String)>,
    ) -> Result<lucidos_engine::core::script_output::ScriptSuccess, String> {
        Err("unused in runner_tests".into())
    }

    async fn execute_staged(
        &self,
        _sandbox: &Sandbox,
        _code: &str,
        _env_vars: Vec<(String, String)>,
        _staging_dir: &Path,
    ) -> Result<String, String> {
        Err("unused in runner_tests".into())
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    workspace: PathBuf,
    python: TestPythonBackend,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    let python = TestPythonBackend::system();
    Fixture {
        _dir: dir,
        workspace,
        python,
    }
}

fn input_with(payload: Value) -> HookInput {
    let pending = PendingEvent {
        event_type: "ChangeProposed".to_string(),
        payload,
    };
    HookInput::masked(&pending, &[])
}

fn input() -> HookInput {
    input_with(json!({"thread_id": "t-1", "summary": "Add a page"}))
}

impl Fixture {
    fn hook_dir(&self) -> PathBuf {
        self.workspace.join(DATA_DIR).join(HOOKS_DIR).join(SLUG)
    }

    fn hook(&self, script: &str, body: &str, timeout_secs: Option<u64>) -> HookDefinition {
        std::fs::create_dir_all(self.hook_dir()).unwrap();
        std::fs::write(self.hook_dir().join(script), body).unwrap();
        self.definition(script, timeout_secs)
    }

    fn definition(&self, script: &str, timeout_secs: Option<u64>) -> HookDefinition {
        let toml =
            format!("name = \"Gate\"\nevent_type = \"ChangeProposed\"\nscript = \"{script}\"\n");
        std::fs::create_dir_all(self.hook_dir()).unwrap();
        std::fs::write(self.hook_dir().join(HOOK_DEFINITION_FILE), &toml).unwrap();
        HookDefinition {
            timeout_secs,
            ..toml::from_str(&toml).unwrap()
        }
    }

    async fn run_with(
        &self,
        definition: &HookDefinition,
        input: &HookInput,
        sandbox: &Sandbox,
        env: &[(String, String)],
    ) -> HookAnswer {
        let confinement = Confinement {
            sandbox,
            python: &self.python,
            env,
        };
        run_hook(
            &self.workspace,
            &self.hook_dir(),
            SLUG,
            definition,
            input,
            &confinement,
        )
        .await
    }

    async fn run(&self, definition: &HookDefinition) -> HookAnswer {
        self.run_with(definition, &input(), &Sandbox::unsandboxed(), &[])
            .await
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.workspace.join(file)).unwrap()
    }
}

fn refusal(answer: HookAnswer, cause: RefusalCause) -> Refusal {
    match answer {
        HookAnswer::Refuse(refusal) if refusal.cause == cause => refusal,
        other => panic!("expected a {cause:?} refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_hook_allows() {
    let hooks = fixture();
    let definition = hooks.hook("check.sh", ALLOW, None);
    assert_eq!(
        hooks.run(&definition).await,
        HookAnswer::Allow {
            events: Vec::new(),
            knowhow: None,
            trace: None
        }
    );
}

#[tokio::test]
async fn a_hook_reads_its_input_on_stdin() {
    let hooks = fixture();
    let definition = hooks.hook("check.sh", &format!("cat > input.json\n{ALLOW}\n"), None);
    assert!(matches!(
        hooks.run(&definition).await,
        HookAnswer::Allow { .. }
    ));
    let input: Value = serde_json::from_str(&hooks.read("input.json")).unwrap();
    assert_eq!(
        input,
        json!({
            "hook": SLUG,
            "event_type": "ChangeProposed",
            "payload": {"thread_id": "t-1", "summary": "Add a page"},
        })
    );
}

#[tokio::test]
async fn a_hook_may_ignore_its_input() {
    let hooks = fixture();
    let definition = hooks.hook("check.sh", ALLOW, None);
    let input = input_with(json!({"text": "x".repeat(512 * 1024)}));
    let answer = hooks
        .run_with(&definition, &input, &Sandbox::unsandboxed(), &[])
        .await;
    assert!(matches!(answer, HookAnswer::Allow { .. }), "{answer:?}");
}

#[tokio::test]
async fn a_hook_refuses_with_its_reason() {
    let hooks = fixture();
    let definition = hooks.hook(
        "check.sh",
        r#"echo '{"answer": "refuse", "reason": "No plan approved."}'"#,
        None,
    );
    let refusal = refusal(hooks.run(&definition).await, RefusalCause::Refused);
    assert_eq!(refusal.reason, "No plan approved.");
    assert_eq!(refusal.detail, None);
}

#[tokio::test]
async fn a_hook_asks_for_input() {
    let hooks = fixture();
    let definition = hooks.hook(
        "check.sh",
        r#"echo '{"answer": "needs-input", "argument": "ticket"}'"#,
        None,
    );
    assert_eq!(
        hooks.run(&definition).await,
        HookAnswer::NeedsInput {
            argument: "ticket".to_string(),
            choices: None,
        }
    );
}

#[tokio::test]
async fn a_hook_returns_domain_events() {
    let hooks = fixture();
    let definition = hooks.hook(
        "check.sh",
        r#"echo '{"answer": "allow", "events": [{"event_type": "TicketLinked", "payload": {"summary": "Linked"}}]}'"#,
        None,
    );
    let HookAnswer::Allow { events, .. } = hooks.run(&definition).await else {
        panic!("expected allow");
    };
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "TicketLinked");
}

#[tokio::test]
async fn a_hook_returning_an_engine_event_is_refused() {
    let hooks = fixture();
    let definition = hooks.hook(
        "check.sh",
        r#"echo '{"answer": "allow", "events": [{"event_type": "ChangeApplied"}]}'"#,
        None,
    );
    let refusal = refusal(hooks.run(&definition).await, RefusalCause::InvalidAnswer);
    assert!(
        refusal.reason.contains("domain events only"),
        "{}",
        refusal.reason
    );
    assert!(refusal.reason.contains(SLUG), "{}", refusal.reason);
}

#[tokio::test]
async fn a_crash_refuses() {
    let hooks = fixture();
    let definition = hooks.hook(
        "check.sh",
        &format!("{ALLOW}\necho boom >&2\nexit 3\n"),
        None,
    );
    let refusal = refusal(hooks.run(&definition).await, RefusalCause::Crashed);
    assert!(refusal.reason.contains("exit code 3"), "{}", refusal.reason);
    assert!(refusal.reason.contains(SLUG), "{}", refusal.reason);
    assert_eq!(refusal.detail.as_deref(), Some("boom"));
}

#[tokio::test]
async fn output_that_is_no_answer_refuses() {
    let hooks = fixture();
    for body in [
        "echo allowed\n",
        "true\n",
        r#"echo '{"answer": "allow", "reason": "x"}'"#,
    ] {
        let definition = hooks.hook("check.sh", body, None);
        refusal(hooks.run(&definition).await, RefusalCause::InvalidAnswer);
    }
}

#[tokio::test]
async fn an_answer_past_the_cap_refuses() {
    let hooks = fixture();
    let definition = hooks.hook(
        "check.sh",
        &format!(
            "head -c {} /dev/zero | tr '\\0' ' '\n{ALLOW}\n",
            ANSWER_BYTES_CAP
        ),
        None,
    );
    let refusal = refusal(hooks.run(&definition).await, RefusalCause::InvalidAnswer);
    assert!(refusal.reason.contains("ran past"), "{}", refusal.reason);
}

#[tokio::test]
async fn a_timeout_refuses_and_kills_the_script() {
    let hooks = fixture();
    let definition = hooks.hook("check.sh", "sleep 3\ntouch late\n", Some(1));
    let started = Instant::now();
    let refusal = refusal(hooks.run(&definition).await, RefusalCause::TimedOut);
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "{:?}",
        started.elapsed()
    );
    assert!(refusal.reason.contains("within 1s"), "{}", refusal.reason);

    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !hooks.workspace.join("late").exists(),
        "the timed-out script ran on"
    );
}

#[tokio::test]
async fn a_timeout_kills_what_the_script_started() {
    let hooks = fixture();
    let definition = hooks.hook("check.sh", "(sleep 3; touch late) &\nwait\n", Some(1));
    refusal(hooks.run(&definition).await, RefusalCause::TimedOut);

    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !hooks.workspace.join("late").exists(),
        "the script's child ran on"
    );
}

#[tokio::test]
async fn a_process_left_holding_stdout_does_not_hold_the_answer() {
    let hooks = fixture();
    let definition = hooks.hook("check.sh", &format!("sleep 5 &\n{ALLOW}\n"), Some(4));
    let started = Instant::now();
    let answer = hooks.run(&definition).await;
    assert_eq!(
        answer,
        HookAnswer::Allow {
            events: Vec::new(),
            knowhow: None,
            trace: None
        }
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn the_timeout_covers_python_setup() {
    let hooks = fixture();
    let definition = hooks.hook("check.py", "import time\ntime.sleep(3)\n", Some(1));
    let started = Instant::now();
    refusal(hooks.run(&definition).await, RefusalCause::TimedOut);
    assert!(
        started.elapsed() < Duration::from_millis(2000),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn the_timeout_stays_under_the_ceiling() {
    assert_eq!(
        effective_timeout(None),
        Duration::from_secs(DEFAULT_TIMEOUT_SECS)
    );
    assert_eq!(effective_timeout(Some(5)), Duration::from_secs(5));
    assert_eq!(effective_timeout(Some(0)), Duration::from_secs(1));
    assert_eq!(
        effective_timeout(Some(TIMEOUT_CEILING_SECS * 10)),
        Duration::from_secs(TIMEOUT_CEILING_SECS)
    );
}

#[tokio::test]
async fn a_missing_script_refuses() {
    let hooks = fixture();
    let definition = hooks.definition("gone.sh", None);
    let refusal = refusal(hooks.run(&definition).await, RefusalCause::Crashed);
    assert!(
        refusal.reason.contains("could not start"),
        "{}",
        refusal.reason
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_script_linked_out_of_its_folder_refuses() {
    let hooks = fixture();
    let outside = hooks.workspace.join("outside.sh");
    std::fs::write(&outside, ALLOW).unwrap();
    let definition = hooks.definition("check.sh", None);
    std::os::unix::fs::symlink(&outside, hooks.hook_dir().join("check.sh")).unwrap();
    let refusal = refusal(hooks.run(&definition).await, RefusalCause::Crashed);
    assert!(
        refusal.reason.contains("links outside"),
        "{}",
        refusal.reason
    );
}

#[tokio::test]
async fn a_hook_gets_the_environment_it_is_given() {
    let hooks = fixture();
    let definition = hooks.hook(
        "check.sh",
        &format!("printf '%s' \"$HOOK_PROBE\" > probe.txt\n{ALLOW}\n"),
        None,
    );
    let env = [("HOOK_PROBE".to_string(), "probe-value".to_string())];
    hooks
        .run_with(&definition, &input(), &Sandbox::unsandboxed(), &env)
        .await;
    assert_eq!(hooks.read("probe.txt"), "probe-value");
}

#[tokio::test]
async fn a_hook_runs_in_its_sandbox() {
    let hooks = fixture();
    let definition = hooks.hook(
        "check.sh",
        &format!("printf '%s' \"${SANDBOXED_ENV}\" > sandboxed.txt\n{ALLOW}\n"),
        None,
    );
    hooks
        .run_with(&definition, &input(), &Sandbox::inherited(), &[])
        .await;
    assert_eq!(hooks.read("sandboxed.txt"), "1");
}

#[tokio::test]
async fn an_echoed_secret_is_masked() {
    let hooks = fixture();
    let url = "postgres://agent:pw-0123456789abcdef@localhost:5432/db";
    let definition = hooks.hook(
        "check.sh",
        r#"printf '{"answer":"refuse","reason":"%s","reenter_prompt":"%s","action":{"label":"%s","prompt":"%s"}}' "${LUCIDOS_DATABASE_URL}" "${LUCIDOS_DATABASE_URL}" "${LUCIDOS_DATABASE_URL}" "${LUCIDOS_DATABASE_URL}""#,
        None,
    );
    let env = [(LUCIDOS_DATABASE_URL.to_string(), url.to_string())];
    let answer = hooks
        .run_with(&definition, &input(), &Sandbox::unsandboxed(), &env)
        .await;
    let refusal = refusal(answer, RefusalCause::Refused);
    let action = refusal.action.unwrap();
    for text in [
        refusal.reason,
        refusal.reenter_prompt.unwrap(),
        action.label,
        action.prompt,
    ] {
        assert!(!text.contains("pw-0123456789abcdef"), "{text}");
    }
}

#[tokio::test]
async fn a_secret_in_a_returned_event_is_masked() {
    let hooks = fixture();
    let url = "postgres://agent:pw-0123456789abcdef@localhost:5432/db";
    let definition = hooks.hook(
        "check.sh",
        &format!(
            r#"printf '{{"answer": "allow", "events": [{{"event_type": "TicketLinked", "payload": {{"%s": ["%s"]}}}}]}}' "${LUCIDOS_DATABASE_URL}" "${LUCIDOS_DATABASE_URL}""#
        ),
        None,
    );
    let env = [(LUCIDOS_DATABASE_URL.to_string(), url.to_string())];
    let answer = hooks
        .run_with(&definition, &input(), &Sandbox::unsandboxed(), &env)
        .await;
    let HookAnswer::Allow { events, .. } = answer else {
        panic!("expected allow, got {answer:?}");
    };
    let payload = Value::Object(events[0].payload.clone()).to_string();
    assert!(!payload.contains("pw-0123456789abcdef"), "{payload}");
}

#[tokio::test]
async fn a_trace_naming_a_secret_is_dropped() {
    let hooks = fixture();
    let secret = "6f1c2a4e-8b3d-4f7a-9c21-0d5e6b7a8c9f";
    let visible = "0a7d5c3b-1e2f-4a6b-8c9d-3e4f5a6b7c8d";
    let env = [("HOOK_TOKEN".to_string(), secret.to_string())];
    for answer in [
        r#""answer": "allow""#,
        r#""answer": "refuse", "reason": "x""#,
    ] {
        for (id, kept) in [(secret, false), (visible, true)] {
            let definition = hooks.hook(
                "check.sh",
                &format!(
                    r#"printf '{{{answer}, "trace": {{"evidence": [{{"role": "approval", "event_id": "{id}"}}]}}}}'"#
                ),
                None,
            );
            let trace = match hooks
                .run_with(&definition, &input(), &Sandbox::unsandboxed(), &env)
                .await
            {
                HookAnswer::Allow { trace, .. } => trace,
                HookAnswer::Refuse(refusal) => {
                    assert_eq!(refusal.cause, RefusalCause::Refused, "{refusal:?}");
                    refusal.trace
                }
                other => panic!("expected allow or refuse, got {other:?}"),
            };
            assert_eq!(trace.is_some(), kept, "{answer} with {id}: {trace:?}");
        }
    }
    let shouted = secret.to_ascii_uppercase();
    let env = [("HOOK_TOKEN".to_string(), shouted.clone())];
    let definition = hooks.hook(
        "check.sh",
        &format!(
            r#"printf '{{"answer": "allow", "trace": {{"evidence": [{{"role": "approval", "event_id": "{shouted}"}}]}}}}'"#
        ),
        None,
    );
    match hooks
        .run_with(&definition, &input(), &Sandbox::unsandboxed(), &env)
        .await
    {
        HookAnswer::Refuse(refusal) => {
            assert_eq!(refusal.cause, RefusalCause::InvalidAnswer, "{refusal:?}");
            assert_eq!(refusal.trace, None);
        }
        other => panic!("an uppercase evidence ID must be invalid, got {other:?}"),
    }
}

#[tokio::test]
async fn a_secret_in_an_event_type_refuses() {
    let hooks = fixture();
    let url = "postgres://agent:pw-0123456789abcdef@localhost:5432/db";
    let definition = hooks.hook(
        "check.sh",
        &format!(
            r#"printf '{{"answer": "allow", "events": [{{"event_type": "%s"}}]}}' "${LUCIDOS_DATABASE_URL}""#
        ),
        None,
    );
    let env = [(LUCIDOS_DATABASE_URL.to_string(), url.to_string())];
    let answer = hooks
        .run_with(&definition, &input(), &Sandbox::unsandboxed(), &env)
        .await;
    let refusal = refusal(answer, RefusalCause::InvalidAnswer);
    assert!(
        refusal.reason.contains("holds a secret"),
        "{}",
        refusal.reason
    );
    assert!(
        !refusal.reason.contains("pw-0123456789abcdef"),
        "{}",
        refusal.reason
    );
}

#[tokio::test]
async fn a_python_hook_answers() {
    let hooks = fixture();
    let definition = hooks.hook(
        "check.py",
        "import json, sys\n\
         event = json.load(sys.stdin)\n\
         reason = event['hook'] + ' saw ' + event['event_type']\n\
         print(json.dumps({'answer': 'refuse', 'reason': reason}))\n",
        None,
    );
    let refusal = refusal(hooks.run(&definition).await, RefusalCause::Refused);
    assert_eq!(refusal.reason, "gate saw ChangeProposed");
}

#[tokio::test]
async fn choices_script_reads_the_query_and_returns_labeled_values() {
    let hooks = fixture();
    hooks.hook(
        "choices.sh",
        r#"input="$(cat)"
           case "$input" in *private-credential*) exit 1 ;; esac
           case "$input" in *'"query":"login"'*) ;; *) exit 1 ;; esac
           case "$input" in *'"event_type":"MessageReceived"'*) ;; *) exit 1 ;; esac
           echo '[{"value":"TK-42","label":"Login timeout"}]'"#,
        None,
    );
    let confinement = Confinement {
        sandbox: &Sandbox::unsandboxed(),
        python: &hooks.python,
        env: &[],
    };
    let input = serde_json::json!({
        "query": "login", "limit": 40,
        "context": {"event_type":"MessageReceived","text":"login private-credential","thread_id":"thread"}
    });
    let choices = run_choices(
        &hooks.workspace,
        &hooks.hook_dir(),
        "choices.sh",
        None,
        input,
        &confinement,
        &["private-credential".into()],
    )
    .await
    .unwrap();
    assert_eq!(
        choices,
        vec![HookChoice {
            value: "TK-42".into(),
            label: "Login timeout".into(),
            description: None,
            create: false,
        }]
    );
}

#[tokio::test]
async fn choices_start_error_keeps_the_cause_and_masks_secrets() {
    let hooks = fixture();
    let confinement = Confinement {
        sandbox: &Sandbox::unsandboxed(),
        python: &hooks.python,
        env: &[],
    };
    let error = run_choices(
        &hooks.workspace,
        &hooks.hook_dir(),
        "hidden-value.sh",
        None,
        json!({}),
        &confinement,
        &["hidden-value".into()],
    )
    .await
    .unwrap_err();
    assert!(error.contains("could not start"), "{error}");
    assert!(!error.contains("hidden-value"), "{error}");
}

#[test]
fn choices_reject_duplicate_values_and_hide_secrets() {
    let duplicate = br#"[{"value":"a","label":"one"},{"value":"a","label":"two"}]"#;
    assert!(parse_choices(duplicate, &[]).is_err());
    let rows =
        br#"[{"value":"hidden-value","label":"Skip"},{"value":"b","label":"Read hidden-value"}]"#;
    let choices = parse_choices(rows, &["hidden-value".into()]).unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].value, "b");
    assert!(!choices[0].label.contains("hidden-value"));
}

#[test]
fn choices_reject_creation_values_beyond_the_input_limit() {
    let rows = serde_json::json!([{
        "value": "x".repeat(HOOK_CREATION_VALUE_LIMIT + 1),
        "label": "Create project",
        "create": true,
    }]);
    let error = parse_choices(&serde_json::to_vec(&rows).unwrap(), &[]).unwrap_err();
    assert!(error.contains("Creation choice values"), "{error}");
}

#[test]
fn hook_suggestions_mask_labels_and_drop_secret_values() {
    let answer = crate::answer::parse(
        r#"{"answer":"needs-input","argument":"ticket","choices":[
            {"value":"TK-42","label":"Ticket","description":"contains private-credential","create":true},
            {"value":"private-credential","label":"Secret"}
        ]}"#,
    ).unwrap();
    let HookAnswer::NeedsInput {
        choices: Some(choices),
        ..
    } = crate::runner::masked_answer("gate", answer, &["private-credential".into()])
    else {
        panic!("expected suggestions");
    };
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].value, "TK-42");
    assert!(choices[0].create);
    assert!(!choices[0]
        .description
        .as_deref()
        .unwrap()
        .contains("private-credential"));
}
