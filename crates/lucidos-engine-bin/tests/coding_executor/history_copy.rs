//! A coding agent that commits, ends the command and then wipes the workspace
//! in the same turn, once per backend.

use std::path::{Path, PathBuf};

use lucidos_engine::core::history_copy::{HistoryCopy, HistorySave, RepairReport};
use lucidos_engine::core::repository_lock::{lock_workspace_repo, MAIN_LOCKS};
use lucidos_engine::core::secret_store::{GitHubCopilotOAuthToken, Secret};
use lucidos_engine::core::PreferenceStore;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;

const E2E: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../lucidos-app/e2e");
const PI_CONTRACT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../scripts/pi-contract/pi-rpc.mjs"
);
const TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(90);

/// `saved` and `restored` wait for the engine, as a slow command would. The
/// sandbox keeps the two emptied folders of a wipe, so `rm` itself fails.
const STEPS: &str = r#"#!/bin/sh
cd "@WORKSPACE@" || exit 7
page="data/apps/example/$2.html"
wait_until() {
  tries=0
  until "$@"; do
    tries=$((tries + 1))
    [ "$tries" -lt 600 ] || exit 9
    sleep 0.05
  done
}
is_saved() { [ "$(cat .lucidos/history/saved-main)" = "$(git rev-parse main)" ]; }
is_restored() { [ -s "$page" ] && git rev-parse -q --verify main >/dev/null; }
case "$1" in
  commit) echo "made by $2" > "$page" && git add "$page" && git commit -qm "page by $2" ;;
  saved) wait_until is_saved ;;
  wipe) rm -rf .git data; [ ! -e .git/HEAD ] && [ ! -e data/apps ] ;;
  restored) wait_until is_restored ;;
  *) exit 8 ;;
esac
"#;

const RUN_STEP: &str = r#"
const waitAfter = { commit: 'saved', wipe: 'restored' };
const runStep = (step) => {
  const done = spawnStep('/bin/sh', ['@STEPS@', step, '@BACKEND@'], { encoding: 'utf8' });
  if (done.status !== 0) throw new Error(`${step} ended with ${done.status}: ${done.stderr}`);
};
"#;

const CLAUDE_TOOLS: &str = r#"for (const step of ['commit', 'wipe']) {
        const id = `toolu_${step}`;
        const from = { session_id: session.sessionId, parent_tool_use_id: null };
        print([{ type: 'assistant', ...from, message: {
          model: 'claude-opus-5-5', id: `msg_${step}`, type: 'message', role: 'assistant',
          usage: { input_tokens: 1, output_tokens: 1 },
          content: [{ type: 'tool_use', id, name: 'Bash', input: { command: step } }] } }]);
        runStep(step);
        print([{ type: 'user', ...from, message: { role: 'user',
          content: [{ type: 'tool_result', tool_use_id: id, content: 'done' }] } }]);
        runStep(waitAfter[step]);
      }
      const reply = finish"#;

const CODEX_TURN_STARTED: &str = "send({method:'turn/started',params:{threadId:'synthetic-session',turn:{id:'synthetic-turn',items:[],status:'inProgress'}}});";

const CODEX_TOOLS: &str = r#"
    for (const step of ['commit', 'wipe']) {
      const at = { threadId: 'synthetic-session', turnId: 'synthetic-turn' };
      const item = { id: step, type: 'commandExecution', command: step };
      send({ method: 'item/started', params: { ...at, startedAtMs: 1,
        item: { ...item, status: 'inProgress' } } });
      runStep(step);
      send({ method: 'item/completed', params: { ...at, completedAtMs: 1,
        item: { ...item, status: 'completed', aggregatedOutput: 'done', exitCode: 0 } } });
      runStep(waitAfter[step]);
    }"#;

const COPILOT_BRANCH: &str =
    "if (prompt.includes('[copilot:bash]') || prompt.includes('[copilot:tool]')) {";

const COPILOT_TOOLS: &str = r#"if (prompt.includes('wipe the workspace')) {
      for (const command of ['commit', 'wipe']) {
        const spec = { toolName: 'bash', permissionKind: 'shell', args: { command } };
        await runToolFlow(session, spec, turnId, signal);
        runStep(waitAfter[command]);
      }
      emitSessionEvent(session, 'assistant.message', { messageId, content: 'Done.', turnId });
      emitSessionEvent(session, 'session.idle', { aborted: false });
      return;
    }
    if (prompt.includes('[copilot:bash]')) {"#;

const COPILOT_SPEC: &str = "    const { toolName, args, permissionKind } = toolSpec;";

const COPILOT_RUN: &str = r#"    const { toolName, args, permissionKind } = toolSpec;
    if (args.command in waitAfter) {
      emitSessionEvent(session, 'tool.execution_start', {
        toolCallId, toolName, arguments: args, turnId });
      runStep(args.command);
      emitSessionEvent(session, 'tool.execution_complete', {
        toolCallId, success: true, result: { content: 'done' }, turnId });
      return { ok: true, output: 'done' };
    }"#;

/// The e2e fakes, patched to run [`STEPS`] as the commands of their turn.
struct Fakes {
    bin: PathBuf,
}

impl Fakes {
    fn new(home: &Path, workspace: &Path) -> Self {
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fakes = Self { bin };
        fakes.program(
            "steps.sh",
            &STEPS.replace("@WORKSPACE@", workspace.to_str().unwrap()),
        );
        fakes.program("lucidos", "#!/bin/sh\nexit 0\n");
        fakes
    }

    fn program(&self, name: &str, text: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let file = self.bin.join(name);
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        file
    }

    fn with_steps(
        &self,
        backend: &str,
        text: &str,
        import: &str,
        patches: &[(&str, &str)],
    ) -> String {
        let mut text = text.to_string();
        for (from, to) in patches {
            assert_eq!(text.matches(from).count(), 1, "the fake changed at: {from}");
            text = text.replace(from, to);
        }
        let run_step = RUN_STEP
            .replace("@STEPS@", self.bin.join("steps.sh").to_str().unwrap())
            .replace("@BACKEND@", backend);
        let (shebang, rest) = text.split_once('\n').unwrap();
        format!("{shebang}\n{import}{run_step}{rest}")
    }

    fn module(&self, backend: &str, source: &str, patches: &[(&str, &str)]) -> String {
        let text = std::fs::read_to_string(Path::new(E2E).join(source)).unwrap();
        let import = "import { spawnSync as spawnStep } from 'node:child_process';";
        self.with_steps(backend, &text, import, patches)
    }

    /// Install the fake of `backend`. Returns the preference that names it, for
    /// a backend that is not looked up by its name.
    fn install(&self, backend: &str) -> Option<(&'static str, PathBuf)> {
        match backend {
            "claude-code" => {
                let text = self.module(
                    backend,
                    "fake-claude-code/claude.mjs",
                    &[
                        ("const reply = finish", CLAUDE_TOOLS),
                        (
                            "models: MODELS, commands: []",
                            "models: MODELS, commands: [], account: { apiProvider: 'gateway' }",
                        ),
                    ],
                );
                let file = self.program("claude.mjs", &text);
                std::os::unix::fs::symlink(file, self.bin.join("claude")).unwrap();
                None
            }
            "codex" => {
                let import = "const { spawnSync: spawnStep } = require('node:child_process');";
                let tools = format!("{CODEX_TURN_STARTED}{CODEX_TOOLS}");
                let patches = [(CODEX_TURN_STARTED, tools.as_str())];
                self.program(
                    "codex",
                    &self.with_steps(backend, FAKE_CODEX, import, &patches),
                );
                None
            }
            "pi" => {
                let text = self.module(
                    backend,
                    "fake-pi/pi.mjs",
                    &[
                        ("../../../../scripts/pi-contract/pi-rpc.mjs", PI_CONTRACT),
                        (
                            "'[pi:text]': { text: 'Pi says hello.' },",
                            "'[pi:text]': { tools: [['bash', { command: 'commit' }], \
                             ['bash', { command: 'wipe' }]] },",
                        ),
                        (
                            "if (blocked) return result(SIBLING_REFUSAL, true);",
                            "runStep(input.command);\n  return result('done');",
                        ),
                        (
                            "if (toolName === QUESTION_TOOL) answers.push(outcome.content[0].text);",
                            "runStep(waitAfter[args.command]);",
                        ),
                    ],
                );
                Some(("coding_agent_pi_path", self.program("fake-pi.mjs", &text)))
            }
            "copilot" => {
                let text = self.module(
                    backend,
                    "fake-copilot/copilot.mjs",
                    &[(COPILOT_BRANCH, COPILOT_TOOLS), (COPILOT_SPEC, COPILOT_RUN)],
                );
                let file = self.program("fake-copilot.mjs", &text);
                Some(("coding_agent_copilot_path", file))
            }
            other => panic!("no fake for {other}"),
        }
    }
}

async fn sign_in_to_copilot(pool: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO github_copilot_accounts \
         (singleton, github_login, oauth_token, signed_in_at, updated_at) \
         VALUES (TRUE, 'octocat', $1, NOW(), NOW())",
    )
    .bind(Secret::<GitHubCopilotOAuthToken>::new(
        "gho_fake_integration_token".to_string(),
    ))
    .execute(pool)
    .await
    .unwrap();
}

async fn git(workspace: &Path, args: &[&str]) {
    lucidos_engine::engine::git_ops::git_ran_ok(args, workspace)
        .await
        .unwrap();
}

async fn run_turn(
    engine: &Arc<lucidos_engine::engine::LucidosEngine>,
    pool: &sqlx::PgPool,
    backend: &str,
) -> Uuid {
    let mut prepared = fixture(pool).await;
    let thread = prepared.request.thread_id;
    sqlx::query(
        "UPDATE thread_summaries SET state='composing', compose_text='wipe the workspace', \
         compose_mode='claude_code', compose_selection=$2 WHERE thread_id=$1",
    )
    .bind(thread)
    .bind(json!({"scope":{"kind":"app","appId":"example"},"codingAgent":backend}))
    .execute(pool)
    .await
    .unwrap();
    refresh_snapshot(pool, &mut prepared).await;
    let receipt =
        submit_saved_draft_for_test(engine, prepared.request, prepared.actor, prepared.authority)
            .await
            .unwrap();
    let queued: serde_json::Value =
        sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
            .bind(receipt.queue_entry_id)
            .fetch_one(pool)
            .await
            .unwrap();
    let turn = engine.clone().execute_thread_queue_entry(ExecutableEntry {
        id: receipt.queue_entry_id,
        request: serde_json::from_value(queued).unwrap(),
    });
    tokio::time::timeout(TIME_LIMIT, turn)
        .await
        .expect("the turn ends")
        .unwrap();
    thread
}

async fn the_wipe_of_a_turn_is_repaired(test: &str, backend: &str) {
    if !lucidos_engine::test_support::in_engine_child(test).await {
        return;
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let (pool, db) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let app = root.join("data/apps/example");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("manifest.json"), r#"{"name":"Synthetic app"}"#).unwrap();
    std::fs::write(app.join("index.html"), "<p>Synthetic</p>").unwrap();
    let engine = new_coding_test_engine(&root, &db).await;
    git(&root, &["config", "user.name", "Test User"]).await;
    git(&root, &["config", "user.email", "test@example.com"]).await;
    git(&root, &["add", "data/apps/example"]).await;
    git(&root, &["commit", "-m", "fixture app"]).await;
    let (copy, mut reports) = HistoryCopy::new(root.clone());
    MAIN_LOCKS.protect(copy);
    if let Some((key, path)) = Fakes::new(&home, &root).install(backend) {
        PreferenceStore::set_row_for_test(&pool, key, path.to_str().unwrap())
            .await
            .unwrap();
    }

    if backend == "copilot" {
        sign_in_to_copilot(&pool).await;
    }
    let thread = run_turn(&engine, &pool, backend).await;

    let failures: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload FROM events WHERE aggregate_id=$1 AND event_type='ResponseFailed'",
    )
    .bind(thread.to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(failures.is_empty(), "{failures:?}");
    assert_one_repair(&mut reports, thread);
    let page = std::fs::read_to_string(app.join(format!("{backend}.html"))).unwrap();
    assert_eq!(page, format!("made by {backend}\n"));
    let index = std::fs::read_to_string(app.join("index.html")).unwrap();
    assert_eq!(index, "<p>Synthetic</p>");
    git(&root, &["fsck", "--full", "--strict"]).await;
    pool.close().await;
    teardown_test_db(&db).await;
}

fn assert_one_repair(reports: &mut UnboundedReceiver<RepairReport>, thread: Uuid) {
    let report = reports.try_recv().expect("the wipe is repaired");
    assert!(report.result.is_ok(), "{report:?}");
    assert_eq!(report.thread, Some(thread));
    assert!(reports.try_recv().is_err(), "one wipe is one repair");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn claude_code_commits_and_wipes_in_one_turn() {
    let test = "history_copy::claude_code_commits_and_wipes_in_one_turn";
    the_wipe_of_a_turn_is_repaired(test, "claude-code").await;
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn codex_commits_and_wipes_in_one_turn() {
    let test = "history_copy::codex_commits_and_wipes_in_one_turn";
    the_wipe_of_a_turn_is_repaired(test, "codex").await;
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn pi_commits_and_wipes_in_one_turn() {
    let test = "history_copy::pi_commits_and_wipes_in_one_turn";
    the_wipe_of_a_turn_is_repaired(test, "pi").await;
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn copilot_commits_and_wipes_in_one_turn() {
    let test = "history_copy::copilot_commits_and_wipes_in_one_turn";
    the_wipe_of_a_turn_is_repaired(test, "copilot").await;
}

#[tokio::test]
async fn a_start_after_a_full_wipe_brings_everything_back() {
    let test = "history_copy::a_start_after_a_full_wipe_brings_everything_back";
    if !lucidos_engine::test_support::in_engine_child(test).await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let notes = ["one", "two"].map(|name| root.join(format!("data/artifacts/{name}.md")));
    git(&root, &["init", "-q", "-b", "main"]).await;
    git(&root, &["config", "user.name", "Test User"]).await;
    git(&root, &["config", "user.email", "test@example.com"]).await;
    std::fs::create_dir_all(root.join("data/artifacts")).unwrap();
    std::fs::write(root.join(".gitignore"), ".lucidos/\n").unwrap();
    for note in &notes {
        std::fs::write(note, "a note").unwrap();
    }
    git(&root, &["add", "-A"]).await;
    git(&root, &["commit", "-qm", "notes"]).await;
    let (copy, mut reports) = HistoryCopy::new(root.clone());
    MAIN_LOCKS.protect(copy);
    assert_eq!(MAIN_LOCKS.save_history(TIME_LIMIT).await, HistorySave::Done);
    std::fs::remove_dir_all(root.join(".git")).unwrap();
    std::fs::remove_dir_all(root.join("data")).unwrap();

    let engine = new_coding_test_engine(&root, &db).await;
    drop(lock_workspace_repo().await);

    let report = reports.try_recv().expect("the wipe is repaired");
    assert!(report.result.is_ok(), "{report:?}");
    assert!(reports.try_recv().is_err(), "one wipe is one repair");
    for note in &notes {
        assert_eq!(std::fs::read_to_string(note).unwrap(), "a note");
    }
    git(&root, &["cat-file", "-e", "main:data/artifacts/one.md"]).await;
    git(&root, &["fsck", "--full", "--strict"]).await;
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}
