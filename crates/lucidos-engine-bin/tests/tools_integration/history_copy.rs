//! A command that wipes its workspace, from each tool that runs one, to the
//! notification the user gets.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use lucidos_engine::core::history_copy::{HistoryCopy, HistorySave, RepairReport};
use lucidos_engine::core::repository_lock::MAIN_LOCKS;
use lucidos_engine::llm::tool_names;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;

const WAIT: Duration = Duration::from_secs(60);
const NOTE: &str = "data/artifacts/note.md";
const LATE: &str = "data/artifacts/late.md";
/// The sandbox keeps the two emptied folders, so `rm` itself fails.
const WIPE: &str = "rm -rf .git data; test ! -e .git/HEAD && test ! -e data/artifacts";
const WIPE_SCRIPT: &str = "data/scripts/wipe.sh";

fn git(root: &Path, args: &[&str]) {
    let done = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}: {done:?}");
}

/// A commit by a program that does not take the repo lock.
fn commit(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    git(root, &["add", file]);
    git(root, &["commit", "-qm", "outside"]);
}

fn read(root: &Path, file: &str) -> String {
    std::fs::read_to_string(root.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

async fn next(reports: &mut UnboundedReceiver<RepairReport>, case: &str) -> RepairReport {
    tokio::time::timeout(WAIT, reports.recv())
        .await
        .unwrap_or_else(|_| panic!("the wipe was not seen: {case}"))
        .unwrap()
}

async fn run_tool(engine: &Arc<LucidosEngine>, tool: &str, args: Value, thread: Uuid) {
    let outcome = engine
        .tool_registry_port()
        .unwrap()
        .execute_tool(engine, tool, &args, "", Uuid::new_v4(), None, thread)
        .await;
    assert!(
        matches!(&outcome, ToolExecutionOutcome::Success(_)),
        "{tool}: {outcome:?}"
    );
}

#[tokio::test]
async fn a_commit_made_before_a_command_survives_its_wipe_on_every_path() {
    let test = "history_copy::a_commit_made_before_a_command_survives_its_wipe_on_every_path";
    if !in_engine_child(test).await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_tools_engine(&db).await;
    let root = workspace.path().canonicalize().unwrap();
    let thread = seed_chat_thread(&engine.event_bus, "clean up").await;
    commit(&root, NOTE, "a note");
    commit(&root, WIPE_SCRIPT, &format!("{WIPE}\n"));
    let (copy, mut reports) = HistoryCopy::new(root.clone());
    MAIN_LOCKS.protect(copy);
    assert_eq!(MAIN_LOCKS.save_history(WAIT).await, HistorySave::Done);

    for path in [
        tool_names::RUN_BASH,
        tool_names::RUN_BASH_BACKGROUND,
        WIPE_SCRIPT,
    ] {
        commit(&root, LATE, path);

        if path == WIPE_SCRIPT {
            engine.execute_script(path, &[], &[], None).await.unwrap();
        } else {
            run_tool(&engine, path, json!({ "command": WIPE }), thread).await;
        }

        let report = next(&mut reports, path).await;
        assert!(report.result.is_ok(), "{path}: {report:?}");
        let ran_by = (path != WIPE_SCRIPT).then_some(thread);
        assert_eq!(report.thread, ran_by, "{path}");
        assert_eq!(MAIN_LOCKS.save_history(WAIT).await, HistorySave::Done);
        assert_eq!(read(&root, LATE), path);
        assert_eq!(read(&root, NOTE), "a note", "{path}");
        git(&root, &["fsck", "--full", "--strict"]);
        assert!(reports.try_recv().is_err(), "{path}: repaired twice");
    }

    pool.close().await;
    engine.pool().close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_file_tool_during_a_wiping_command_repairs_it_first() {
    let test = "history_copy::a_file_tool_during_a_wiping_command_repairs_it_first";
    if !in_engine_child(test).await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_tools_engine(&db).await;
    let root = workspace.path().canonicalize().unwrap();
    let thread = seed_chat_thread(&engine.event_bus, "write").await;
    commit(&root, NOTE, "a note");
    commit(&root, "data/artifacts/other.md", "another note");
    let (copy, mut reports) = HistoryCopy::new(root.clone());
    MAIN_LOCKS.protect(copy);
    assert_eq!(MAIN_LOCKS.save_history(WAIT).await, HistorySave::Done);

    for wipe in ["rm -rf data", WIPE] {
        let running = MAIN_LOCKS.watch_command(None);
        let wiped = Command::new("sh")
            .args(["-c", wipe])
            .current_dir(&root)
            .status();
        assert!(wiped.unwrap().success());

        let args = json!({ "path": "artifacts/new.md", "content": wipe });
        run_tool(&engine, tool_names::WRITE_FILE, args, thread).await;

        let report = reports.try_recv().expect(wipe);
        assert!(report.result.is_ok(), "{wipe}: {report:?}");
        assert_eq!(read(&root, NOTE), "a note", "{wipe}");
        assert_eq!(read(&root, "data/artifacts/new.md"), wipe);
        git(&root, &["cat-file", "-e", &format!("main:{NOTE}")]);
        git(&root, &["cat-file", "-e", "main:data/artifacts/new.md"]);
        drop(running);
        assert_eq!(MAIN_LOCKS.save_history(WAIT).await, HistorySave::Done);
    }

    pool.close().await;
    engine.pool().close().await;
    teardown_test_db(&db).await;
}

async fn next_notification(pool: &sqlx::PgPool, seen: &mut Vec<Uuid>) -> (String, String, Value) {
    let sql = "SELECT notice.id, notice.title, notice.message, notice.tap FROM events, \
               jsonb_to_record(payload->'data') \
               AS notice(id uuid, title text, message text, tap jsonb) \
               WHERE event_type = 'NotificationCreated' AND NOT notice.id = ANY($1)";
    let found = async {
        loop {
            let row: Option<(Uuid, String, String, Value)> = sqlx::query_as(sql)
                .bind(seen.as_slice())
                .fetch_optional(pool)
                .await
                .unwrap();
            if let Some(row) = row {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let (id, title, message, tap) = tokio::time::timeout(WAIT, found).await.expect("a notice");
    seen.push(id);
    (title, message, tap)
}

async fn copy_state(engine: &Arc<LucidosEngine>) -> Value {
    let path = "/api/v1/backup/history-copy";
    let (status, body) = send_json(
        router_for(engine),
        "GET",
        path,
        stamped_device_headers("test-device"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn the_user_is_told_about_a_repair_and_about_one_that_failed() {
    let test = "history_copy::the_user_is_told_about_a_repair_and_about_one_that_failed";
    if !in_engine_child(test).await {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_tools_engine(&db).await;
    let root = workspace.path().canonicalize().unwrap();
    let thread = seed_chat_thread(&engine.event_bus, "clean up").await;
    sqlx::query("UPDATE thread_summaries SET title = 'Clean up reports' WHERE thread_id = $1")
        .bind(thread)
        .execute(&pool)
        .await
        .unwrap();
    commit(&root, NOTE, "a note");
    commit(&root, "data/artifacts/other.md", "another note");
    assert_eq!(copy_state(&engine).await["state"], "building");

    let reports = history_copy_wiring::protect(&root);
    history_copy_wiring::spawn_workers(&engine, reports);
    assert_eq!(MAIN_LOCKS.save_history(WAIT).await, HistorySave::Done);
    assert_eq!(copy_state(&engine).await["state"], "current");

    let mut seen = Vec::new();
    let backup = lucidos_engine::engine::thread_events::notification::SettingsPage::BACKUP;
    let backup = serde_json::to_value(backup.tap()).unwrap();
    let wipe = |command: &str| json!({ "command": command });
    run_tool(&engine, tool_names::RUN_BASH, wipe(WIPE), thread).await;
    let (title, message, tap) = next_notification(&pool, &mut seen).await;
    assert_eq!(title, "Workspace files restored");
    let opening =
        "This workspace's files were deleted while “Clean up reports” ran a command. Lucidos put back";
    assert!(message.starts_with(opening), "{message}");
    assert_eq!(tap["to"]["target"], "thread", "{tap}");
    assert_eq!(tap["to"]["id"], thread.to_string(), "{tap}");

    commit(
        &root,
        WIPE_SCRIPT,
        "rm -rf data; test ! -e data/artifacts\n",
    );
    engine
        .execute_script(WIPE_SCRIPT, &[], &[], None)
        .await
        .unwrap();
    let (title, message, tap) = next_notification(&pool, &mut seen).await;
    assert_eq!(title, "Workspace files restored");
    assert!(
        message.starts_with("This workspace's files were deleted. "),
        "{message}"
    );
    assert_eq!(tap, backup);

    let outside = tempfile::tempdir().unwrap();
    let blocked = format!(
        "rm -rf data; mkdir -p data && ln -s '{}' data/artifacts",
        outside.path().display()
    );
    run_tool(&engine, tool_names::RUN_BASH, wipe(&blocked), thread).await;
    let (title, message, tap) = next_notification(&pool, &mut seen).await;
    assert_eq!(title, "Workspace files could not be restored");
    assert!(message.contains("Settings → System → Backup"), "{message}");
    assert_eq!(tap, backup);
    let state = copy_state(&engine).await;
    assert_eq!(state["state"], "missing", "{state}");
    assert!(
        message.contains(state["reason"].as_str().unwrap().trim_end_matches('.')),
        "{message} names another reason than {state}"
    );
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);

    pool.close().await;
    engine.pool().close().await;
    teardown_test_db(&db).await;
}
