use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::price_file::PriceFile;
use super::{
    age_events, choose_module, deps, deps_with, line_response, seed, seed_artifact, EchoProvider,
    TestDeps, COMPACTOR_EFFORT, COMPACTOR_MODEL, NO_ESTIMATE, TEST_LANE,
};
use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::summary_tree::compactor::{CompactionModel, Compactor, CompactorDeps, Drained};
use crate::engine::summary_tree::spend::StartEstimate;
use crate::engine::summary_tree::store::{self, StoredNode};
use crate::engine::summary_tree::workspace_log::WorkspaceLog;
use crate::engine::summary_tree::{
    fold, shape, BackfillProgress, NodeAddr, SummaryScope, HORIZON_SECS, NODE_BYTES, READY_DAYS,
};
use crate::engine::thread_events::EventChannel;
use crate::llm::provider::{LlmProvider, LlmResponse, Message};
use crate::test_support::{aux_captures, setup_test_db, teardown_test_db};

const MARKER: &str = "zebraquilt";
const SHORT_USER_TEXT: &str = "remember the zebraquilt blue door";

pub(super) struct Fixture {
    pub(super) chat: Uuid,
    coding: Uuid,
    quiet_trigger: Uuid,
    home: Uuid,
}

pub(super) async fn seed_workspace(pool: &PgPool, bus: &EventBus) -> Fixture {
    let home = crate::engine::home_thread::ensure_home_thread(bus, pool)
        .await
        .expect("create the home thread");
    let chat = Uuid::new_v4();
    seed(
        bus,
        chat,
        EventChannel::Chat,
        vec![
            json!({"type": "MessageReceived", "text": SHORT_USER_TEXT, "mode": "human"}),
            json!({"type": "ToolCalled", "name": "read_file", "args": {"path": "door.md"}}),
            json!({"type": "ToolResult", "name": "read_file",
                   "result": format!("{MARKER} {}", "the door is blue. ".repeat(50))}),
            json!({"type": "TextStreamed", "text": format!("The {MARKER} door is blue. {}", "Noted. ".repeat(90))}),
            json!({"type": "ResponseGenerated", "text": format!("The {MARKER} door is blue. {}", "Noted. ".repeat(90))}),
            json!({"type": "MessageReceived", "mode": "human",
                   "text": format!("OVERSHOOT {MARKER} {}", "a long paste. ".repeat(50))}),
            json!({"type": "ResponseGenerated", "text": "ok"}),
        ],
    )
    .await;

    let coding = Uuid::new_v4();
    seed(
        bus,
        coding,
        EventChannel::CodingAgent,
        vec![
            json!({"type": "SessionStarted", "session_id": "s1"}),
            json!({"type": "MessageReceived", "text": "fix the parser", "mode": "human"}),
            json!({"type": "CodingAgentTextStreamed", "text": "Looking at the parser."}),
            json!({"type": "ResponseGenerated", "text": format!("Fixed the parser. {}", "Details. ".repeat(80))}),
            json!({"type": "CodingAgentIdled"}),
            json!({"type": "MessageReceived", "text": "now the docs", "mode": "human"}),
            json!({"type": "ResponseGenerated", "text": "Docs updated."}),
            json!({"type": "CodingAgentIdled"}),
        ],
    )
    .await;

    let quiet_trigger = Uuid::new_v4();
    seed(
        bus,
        quiet_trigger,
        EventChannel::Trigger,
        vec![
            json!({"type": "TriggerStarted", "trigger_id": "t1", "prompt": "check the mail"}),
            json!({"type": "ResponseGenerated", "text": "No new mail."}),
        ],
    )
    .await;

    seed_artifact(bus, "artifacts/notes/plan.md", "c1", None).await;
    seed_artifact(bus, "artifacts/photos/door.png", "c2", None).await;
    age_events(pool).await;
    Fixture {
        chat,
        coding,
        quiet_trigger,
        home,
    }
}

pub(super) async fn run_to_rest(compactor: &Arc<Compactor>) -> Vec<(SummaryScope, Drained)> {
    compactor.seed().await.expect("seed");
    drain_to_rest(compactor).await
}

const MAX_DRAIN_ROUNDS: usize = 1_000;

pub(super) async fn drain_to_rest(compactor: &Arc<Compactor>) -> Vec<(SummaryScope, Drained)> {
    let mut outcomes = Vec::new();
    for _ in 0..MAX_DRAIN_ROUNDS {
        let round = compactor.drain_queue().await;
        if round.is_empty() {
            return outcomes;
        }
        outcomes.extend(round);
    }
    panic!("the queue never came to rest in {MAX_DRAIN_ROUNDS} rounds");
}

fn compactor(pool: &PgPool, bus: &EventBus, deps: Arc<dyn CompactorDeps>) -> Arc<Compactor> {
    Compactor::new(pool.clone(), bus.clone(), deps)
}

pub(super) fn compactor_with_waits(
    pool: &PgPool,
    bus: &EventBus,
    deps: Arc<dyn CompactorDeps>,
    waits: crate::engine::summary_tree::breaker::Waits,
) -> Arc<Compactor> {
    Compactor::with_breaker_waits(pool.clone(), bus.clone(), deps, waits)
}

pub(super) type Snapshot = BTreeSet<(String, i64, i64, Option<Uuid>, String)>;

pub(super) async fn snapshot(pool: &PgPool) -> Snapshot {
    let rows: Vec<(String, i64, i64, Option<Uuid>, String)> =
        sqlx::query_as("SELECT scope, start, span, source_event_id, text FROM summary_tree_nodes")
            .fetch_all(pool)
            .await
            .unwrap();
    rows.into_iter().collect()
}

async fn drop_every_node(pool: &PgPool) {
    sqlx::query("DELETE FROM summary_tree_nodes")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM summary_tree_scopes")
        .execute(pool)
        .await
        .unwrap();
}

async fn thread_len(pool: &PgPool, id: Uuid) -> u64 {
    let info = store::thread_in_scope(pool, id).await.unwrap().unwrap();
    store::load_thread_log(pool, id, info.kind)
        .await
        .unwrap()
        .log
        .entries
        .len() as u64
}

async fn workspace_log(pool: &PgPool) -> WorkspaceLog {
    let mut log = WorkspaceLog::default();
    log.extend(pool).await.unwrap();
    log
}

async fn assert_complete(pool: &PgPool, scope: SummaryScope, len: u64) {
    let nodes = store::load_nodes(pool, scope).await.unwrap();
    let have: BTreeSet<NodeAddr> = nodes.keys().copied().collect();
    let want: BTreeSet<NodeAddr> = shape::complete_addresses(len).into_iter().collect();
    assert_eq!(
        have,
        want,
        "{} is not a complete tree over {len}",
        scope.as_db()
    );
}

pub(super) async fn assert_every_scope_complete(pool: &PgPool, fixture: &Fixture) {
    for id in [fixture.chat, fixture.coding, fixture.home] {
        let len = thread_len(pool, id).await;
        assert_complete(pool, SummaryScope::Thread(id), len).await;
    }
    let len = workspace_log(pool).await.leaves.len() as u64;
    assert_complete(pool, SummaryScope::Workspace, len).await;
}

async fn dirty_ids(pool: &PgPool) -> Vec<Uuid> {
    store::dirty_threads(pool, READY_DAYS)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.thread_id)
        .collect()
}

async fn texts_containing(pool: &PgPool, needle: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT scope || ' ' || text FROM summary_tree_nodes WHERE text ILIKE $1")
        .bind(format!("%{needle}%"))
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn dropping_every_node_and_rebuilding_lands_on_the_same_tree() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;

    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    assert_every_scope_complete(&pool, &fixture).await;
    assert!(store::is_ready(&pool).await.unwrap());
    let first = snapshot(&pool).await;

    drop_every_node(&pool).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    assert_eq!(snapshot(&pool).await, first);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_new_workspace_is_ready_without_a_model_call() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    crate::engine::home_thread::ensure_home_thread(&bus, &pool)
        .await
        .expect("create the home thread");
    let model = Arc::new(EchoProvider::new());

    run_to_rest(&compactor(&pool, &bus, deps_with(model.clone()))).await;

    assert!(store::is_ready(&pool).await.unwrap());
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_artifact_holding_a_nul_byte_still_lets_the_backfill_finish() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    crate::engine::home_thread::ensure_home_thread(&bus, &pool)
        .await
        .expect("create the home thread");
    seed_artifact(&bus, "artifacts/clip.mov", "c1", None).await;
    age_events(&pool).await;
    let deps = Arc::new(TestDeps {
        provider: Some(Arc::new(EchoProvider::new())),
        artifacts: vec![("clip.mov".to_string(), "\0\0\0\x6cmoov\0".to_string())],
        estimate: None,
    });

    let outcomes = run_to_rest(&compactor(&pool, &bus, deps)).await;

    assert!(
        outcomes.iter().all(|(_, d)| matches!(d, Drained::Complete)),
        "{outcomes:?}"
    );
    assert!(store::is_ready(&pool).await.unwrap());
    assert!(!texts_containing(&pool, "moov").await.is_empty());
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_workspace_is_caught_up_only_once_its_newest_leaf_is_reflected() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    assert!(!store::caught_up(&pool).await.unwrap());

    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    c.mark_dirty(SummaryScope::Workspace, false);
    c.drain_queue().await;
    assert!(
        !store::caught_up(&pool).await.unwrap(),
        "the workspace tree is built, the thread trees are not"
    );
    run_to_rest(&c).await;
    assert!(store::caught_up(&pool).await.unwrap());

    seed_artifact(&bus, "artifacts/notes/later.md", "c3", None).await;
    assert!(!store::caught_up(&pool).await.unwrap());
    age_events(&pool).await;
    run_to_rest(&c).await;
    assert!(store::caught_up(&pool).await.unwrap());

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_workspace_log_holds_turns_and_artifact_writes() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;

    let log = workspace_log(&pool).await;
    let threads: Vec<Option<Uuid>> = log.leaves.iter().map(|l| l.thread_id()).collect();
    assert_eq!(
        threads,
        vec![
            Some(fixture.chat),
            Some(fixture.chat),
            Some(fixture.coding),
            Some(fixture.coding),
            None,
        ],
        "two chat turns, two coding turns (their empty idles skipped), one text artifact"
    );

    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    let quiet = store::load_nodes(&pool, SummaryScope::Thread(fixture.quiet_trigger))
        .await
        .unwrap();
    assert!(quiet.is_empty());

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_trigger_thread_joins_when_the_owner_writes_in_it() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let before = workspace_log(&pool).await.leaves.len();

    seed(
        &bus,
        fixture.quiet_trigger,
        EventChannel::Chat,
        vec![
            json!({"type": "MessageReceived", "text": "mark them read", "mode": "human"}),
            json!({"type": "ResponseGenerated", "text": "Marked."}),
        ],
    )
    .await;
    age_events(&pool).await;

    let log = workspace_log(&pool).await;
    assert_eq!(log.leaves.len(), before + 1);
    assert_eq!(
        log.leaves.last().unwrap().thread_id(),
        Some(fixture.quiet_trigger)
    );
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    assert_eq!(thread_len(&pool, fixture.quiet_trigger).await, 4);
    assert_complete(&pool, SummaryScope::Thread(fixture.quiet_trigger), 4).await;

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_leaf_younger_than_the_horizon_is_read_on_the_next_drain() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_artifact(&bus, "artifacts/notes/plan.md", "c1", None).await;

    let mut log = WorkspaceLog::default();
    assert!(
        log.extend(&pool).await.unwrap(),
        "the young write is pending"
    );
    assert!(log.leaves.is_empty());

    age_events(&pool).await;
    assert!(!log.extend(&pool).await.unwrap());
    assert_eq!(log.leaves.len(), 1);
    assert!(!log.extend(&pool).await.unwrap());
    assert_eq!(log.leaves.len(), 1, "a leaf is read once");

    teardown_test_db(&db_name).await;
}

fn zoom_to_leaves(addr: NodeAddr, nodes: &HashMap<NodeAddr, StoredNode>, out: &mut Vec<u64>) {
    assert!(
        nodes.contains_key(&addr),
        "zoom reached {addr}, which is not built"
    );
    match addr.children() {
        None => out.push(addr.start),
        Some((a, b)) => {
            zoom_to_leaves(a, nodes, out);
            zoom_to_leaves(b, nodes, out);
        }
    }
}

#[tokio::test]
async fn every_leaf_is_reachable_from_the_root_down_to_its_event() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;

    let scopes = [
        SummaryScope::Thread(fixture.chat),
        SummaryScope::Thread(fixture.coding),
        SummaryScope::Workspace,
    ];
    for scope in scopes {
        let nodes = store::load_nodes(&pool, scope).await.unwrap();
        let len = nodes.keys().filter(|a| a.is_leaf()).count() as u64;
        let texts: HashMap<NodeAddr, String> =
            nodes.iter().map(|(a, n)| (*a, n.text.clone())).collect();
        let mut reached = Vec::new();
        for root in fold::built_cover(len, |a| texts.get(&a).map(String::len)) {
            zoom_to_leaves(root, &nodes, &mut reached);
        }
        assert_eq!(reached, (0..len).collect::<Vec<_>>(), "{}", scope.as_db());

        for (addr, node) in &nodes {
            assert!(node.text.len() <= NODE_BYTES, "{addr} is over the size");
            if !addr.is_leaf() {
                continue;
            }
            let source = node.source_event_id.expect("a leaf names its event");
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM events WHERE id = $1)")
                    .bind(source)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert!(exists, "{addr} names an event that is not there");
        }
    }

    let info = store::thread_in_scope(&pool, fixture.chat)
        .await
        .unwrap()
        .unwrap();
    let log = store::load_thread_log(&pool, fixture.chat, info.kind)
        .await
        .unwrap()
        .log;
    let nodes = store::load_nodes(&pool, SummaryScope::Thread(fixture.chat))
        .await
        .unwrap();
    for (i, entry) in log.entries.iter().enumerate() {
        let leaf = &nodes[&NodeAddr::leaf(i as u64)];
        assert_eq!(leaf.source_event_id, Some(entry.event_id));
        if leaf.model.is_none() {
            assert_eq!(leaf.text, entry.message());
        }
    }
    assert_eq!(
        nodes[&NodeAddr::leaf(0)].text,
        format!(
            "{}: {SHORT_USER_TEXT}",
            crate::engine::summary_tree::log::EntryKind::Prompt(
                crate::engine::thread_events::ActorMode::Human
            )
            .as_str()
        )
    );

    let workspace = store::load_nodes(&pool, SummaryScope::Workspace)
        .await
        .unwrap();
    let turn = &workspace[&NodeAddr::leaf(0)];
    assert_eq!(turn.source_thread_id, Some(fixture.chat));
    assert_eq!(
        log.turn(turn.source_event_id.unwrap()).unwrap().entries,
        0..4
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_overlong_line_is_asked_again_and_every_call_is_recorded() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let deps = Arc::new(TestDeps {
        provider: Some(provider.clone()),
        artifacts: vec![],
        estimate: None,
    });
    run_to_rest(&compactor(&pool, &bus, deps)).await;

    let nodes = store::load_nodes(&pool, SummaryScope::Thread(fixture.chat))
        .await
        .unwrap();
    let overshoot = &nodes[&NodeAddr::leaf(4)];
    assert!(overshoot.text.starts_with("sum["), "{}", overshoot.text);
    assert_eq!(overshoot.model.as_deref(), Some(COMPACTOR_MODEL));

    let written = nodes.values().filter(|n| n.model.is_some()).count();
    let captures = aux_captures(&pool, fixture.chat, "summary_compaction").await;
    assert!(
        captures.len() > written,
        "{} captures for {written} written nodes, one of which took two rounds",
        captures.len()
    );
    for capture in &captures {
        assert_eq!(capture["model"], COMPACTOR_MODEL, "{capture}");
    }

    let selections = provider.selections.lock().unwrap().clone();
    assert!(!selections.is_empty());
    for (model, effort) in selections.iter() {
        assert_eq!(model.as_deref(), Some(COMPACTOR_MODEL));
        assert_eq!(effort.as_deref(), Some(COMPACTOR_EFFORT));
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_artifact_only_build_records_every_call_on_the_home_thread() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let notes = format!("# Notes\n{}", "A line of the notes. ".repeat(40));
    let mut artifacts = Vec::new();
    for i in 0..8 {
        seed_artifact(&bus, &format!("artifacts/notes/n{i}.md"), "c1", None).await;
        artifacts.push((format!("notes/n{i}.md"), notes.clone()));
    }
    age_events(&pool).await;
    let deps = Arc::new(TestDeps {
        provider: Some(Arc::new(EchoProvider::new())),
        artifacts,
        estimate: None,
    });
    run_to_rest(&compactor(&pool, &bus, deps)).await;

    let nodes = store::load_nodes(&pool, SummaryScope::Workspace)
        .await
        .unwrap();
    let written = nodes.values().filter(|n| n.model.is_some()).count();
    assert_eq!(written, 9, "eight artifact leaves and the top merge");
    let home: Uuid = sqlx::query_scalar("SELECT thread_id FROM thread_summaries WHERE is_home")
        .fetch_one(&pool)
        .await
        .expect("a home thread to record on");
    let captures = aux_captures(&pool, home, "summary_compaction").await;
    assert_eq!(
        captures.len(),
        written,
        "one capture per model-written node"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_artifact_leaf_records_on_its_writer_thread() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let home = crate::engine::home_thread::ensure_home_thread(&bus, &pool)
        .await
        .unwrap();
    let writer = Uuid::new_v4();
    seed(
        &bus,
        writer,
        EventChannel::Chat,
        vec![
            json!({"type": "MessageReceived", "text": "save the notes", "mode": "human"}),
            json!({"type": "ResponseGenerated", "text": "Saved."}),
        ],
    )
    .await;
    seed_artifact(&bus, "artifacts/notes/plan.md", "c1", Some(writer)).await;
    seed_artifact(&bus, "artifacts/notes/later.md", "c2", Some(Uuid::new_v4())).await;
    age_events(&pool).await;
    let notes = format!("# Notes\n{}", "A line of the notes. ".repeat(40));
    let deps = Arc::new(TestDeps {
        provider: Some(Arc::new(EchoProvider::new())),
        artifacts: vec![
            ("notes/plan.md".to_string(), notes.clone()),
            ("notes/later.md".to_string(), notes),
        ],
        estimate: None,
    });
    run_to_rest(&compactor(&pool, &bus, deps)).await;

    let leaves = workspace_log(&pool).await.leaves;
    let anchors: Vec<Option<Uuid>> = leaves.iter().map(|l| l.capture_thread()).collect();
    assert_eq!(anchors, vec![Some(writer), Some(writer), None]);
    let on_writer = aux_captures(&pool, writer, "summary_compaction").await;
    assert_eq!(on_writer.len(), 1);
    let on_home = aux_captures(&pool, home, "summary_compaction").await;
    assert_eq!(on_home.len(), 1, "the later notes' writer is gone");

    teardown_test_db(&db_name).await;
}

#[test]
fn a_deleted_writer_is_forgotten_from_its_leaves() {
    use crate::engine::summary_tree::workspace_log::WorkspaceLeaf;
    let (kept, deleted) = (Uuid::new_v4(), Uuid::new_v4());
    let artifact = |writer| WorkspaceLeaf::Artifact {
        event_id: Uuid::new_v4(),
        path: "notes/plan.md".to_string(),
        commit: "c1".to_string(),
        verb: "created",
        writer_thread_id: Some(writer),
    };
    let mut leaves = [artifact(kept), artifact(deleted)];
    for leaf in &mut leaves {
        leaf.forget_writer_in(&[deleted].into_iter().collect());
    }
    let anchors: Vec<Option<Uuid>> = leaves.iter().map(|l| l.capture_thread()).collect();
    assert_eq!(anchors, vec![Some(kept), None]);
    assert!(
        leaves.iter().all(|l| l.thread_id().is_none()),
        "a writer never makes a leaf its thread's, so a delete keeps it"
    );
}

#[tokio::test]
async fn without_a_model_only_free_nodes_are_built() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let none = Arc::new(TestDeps {
        provider: None,
        artifacts: Vec::new(),
        estimate: None,
    });
    let c = compactor(&pool, &bus, none);
    c.seed().await.unwrap();
    let outcomes = c.drain_queue().await;
    assert!(outcomes.contains(&(
        SummaryScope::Thread(fixture.chat),
        Drained::ModelUnavailable
    )));
    let nodes = store::load_nodes(&pool, SummaryScope::Thread(fixture.chat))
        .await
        .unwrap();
    assert!(nodes.values().all(|n| n.model.is_none()));
    assert!(nodes.contains_key(&NodeAddr::leaf(0)));
    assert!(!store::is_ready(&pool).await.unwrap());

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_restart_mid_build_resumes_without_duplicates_or_gaps() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;

    let first = compactor(&pool, &bus, deps(EchoProvider::failing_calls(2..4)));
    first.seed().await.unwrap();
    let outcomes = first.drain_queue().await;
    assert!(outcomes.iter().any(|(_, o)| *o == Drained::Failed));
    assert!(!store::is_ready(&pool).await.unwrap());
    let partial = snapshot(&pool).await;
    assert!(!partial.is_empty());
    drop(first);

    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    assert_every_scope_complete(&pool, &fixture).await;
    assert!(store::is_ready(&pool).await.unwrap());
    let resumed = snapshot(&pool).await;
    assert!(
        partial.is_subset(&resumed),
        "a node built before the stop changed"
    );

    drop_every_node(&pool).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    assert_eq!(snapshot(&pool).await, resumed);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_restart_requeues_only_scopes_with_newer_events() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    age_events(&pool).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    assert!(dirty_ids(&pool).await.is_empty());

    seed(
        &bus,
        fixture.coding,
        EventChannel::CodingAgent,
        vec![json!({"type": "MessageReceived", "text": "and the tests", "mode": "human"})],
    )
    .await;
    assert_eq!(dirty_ids(&pool).await, vec![fixture.coding]);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_failing_node_never_wedges_the_queue() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let poisoned = Uuid::new_v4();
    seed(
        &bus,
        poisoned,
        EventChannel::Chat,
        vec![
            json!({"type": "MessageReceived", "mode": "human",
                   "text": format!("POISON {}", "pill ".repeat(200))}),
            json!({"type": "ResponseGenerated", "text": "ok"}),
        ],
    )
    .await;
    age_events(&pool).await;

    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    c.seed().await.unwrap();
    let outcomes: HashMap<SummaryScope, Drained> = c.drain_queue().await.into_iter().collect();
    assert_eq!(outcomes[&SummaryScope::Thread(poisoned)], Drained::Failed);
    for id in [fixture.chat, fixture.coding] {
        assert!(matches!(
            outcomes[&SummaryScope::Thread(id)],
            Drained::Complete
        ));
        let len = thread_len(&pool, id).await;
        assert_complete(&pool, SummaryScope::Thread(id), len).await;
    }
    assert_eq!(outcomes[&SummaryScope::Workspace], Drained::Failed);
    let workspace = store::load_nodes(&pool, SummaryScope::Workspace)
        .await
        .unwrap();
    assert_eq!(workspace.keys().filter(|a| a.is_leaf()).count(), 5);
    assert!(!store::is_ready(&pool).await.unwrap());

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_deleted_thread_leaves_no_words_in_any_tree() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let model = Arc::new(EchoProvider::new());
    let c = compactor(&pool, &bus, deps_with(model.clone()));
    run_to_rest(&c).await;
    assert!(!texts_containing(&pool, MARKER).await.is_empty());
    let calls_before = model.calls.load(Ordering::SeqCst);

    let mut tx = pool.begin().await.unwrap();
    store::delete_family(&mut tx, &[fixture.chat])
        .await
        .unwrap();
    for sql in [
        "DELETE FROM events WHERE thread_id = $1",
        "DELETE FROM thread_summaries WHERE thread_id = $1",
    ] {
        sqlx::query(sql)
            .bind(fixture.chat)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(texts_containing(&pool, MARKER).await, Vec::<String>::new());

    c.forget_threads(&[fixture.chat]);
    drain_to_rest(&c).await;
    assert_eq!(model.calls.load(Ordering::SeqCst), calls_before);
    assert_eq!(texts_containing(&pool, MARKER).await, Vec::<String>::new());
    let len = workspace_log(&pool).await.leaves.len() as u64;
    assert_eq!(len, 3, "two coding turns and one artifact remain");
    assert_complete(&pool, SummaryScope::Workspace, len).await;

    let after_delete = snapshot(&pool).await;
    drop_every_node(&pool).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    assert_eq!(snapshot(&pool).await, after_delete);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_rebuild_count_names_the_model_written_merges_a_delete_drops() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;

    let expected: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM summary_tree_nodes \
         WHERE scope = 'workspace' AND span > 1 AND model IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let count = store::family_rebuild_count(&mut tx, &[fixture.chat])
        .await
        .unwrap();
    assert_eq!(count, expected);
    let none = store::family_rebuild_count(&mut tx, &[fixture.quiet_trigger])
        .await
        .unwrap();
    assert_eq!(none, 0);
    tx.rollback().await.unwrap();

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_paused_compactor_builds_nothing_until_it_resumes() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let compactor = compactor(&pool, &bus, deps_with(provider.clone()));

    compactor.pause();
    run_to_rest(&compactor).await;
    assert!(
        snapshot(&pool).await.is_empty(),
        "a paused compactor wrote nodes"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(!store::is_ready(&pool).await.unwrap());

    compactor.resume().await;
    run_to_rest(&compactor).await;
    assert_every_scope_complete(&pool, &fixture).await;
    assert!(store::is_ready(&pool).await.unwrap());
    teardown_test_db(&db_name).await;
}

pub(super) fn backfill_frames(
    rx: &mut tokio::sync::broadcast::Receiver<crate::engine::event_bus::EmittedEvent>,
) -> Vec<SystemEvent> {
    use tokio::sync::broadcast::error::TryRecvError;
    let mut frames = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(emitted) => {
                if let BusEvent::System(
                    frame @ (SystemEvent::TreeBackfillProgressed { .. }
                    | SystemEvent::TreeBackfillCompleted { .. }
                    | SystemEvent::TreeBackfillReset {}),
                ) = emitted.typed
                {
                    frames.push(frame);
                }
            }
            Err(TryRecvError::Lagged(_)) => continue,
            Err(_) => return frames,
        }
    }
}

pub(super) fn progress_of(frames: &[SystemEvent]) -> Vec<BackfillProgress> {
    frames
        .iter()
        .filter_map(|f| match f {
            SystemEvent::TreeBackfillProgressed { progress } => Some(progress.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn the_backfill_counts_every_tree_and_completes_once() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let mut rx = bus.subscribe();
    let c = compactor(&pool, &bus, deps(EchoProvider::new()));

    run_to_rest(&c).await;
    let frames = backfill_frames(&mut rx);
    let progress = progress_of(&frames);
    assert_eq!(progress.first().map(|p| (p.done, p.total)), Some((0, 4)));
    for pair in progress.windows(2) {
        assert!(
            pair[0].done <= pair[1].done,
            "the count went back: {progress:?}"
        );
    }
    let (last, before) = progress.split_last().expect("frames");
    assert!(before
        .iter()
        .all(|p| p.done < p.total && !p.ready && !p.waiting_for_model));
    assert_eq!((last.done, last.total, last.ready), (4, 4, true));
    let completed: Vec<&SystemEvent> = frames
        .iter()
        .filter(|f| matches!(f, SystemEvent::TreeBackfillCompleted { .. }))
        .collect();
    assert_eq!(completed.len(), 1, "{frames:?}");
    assert!(matches!(
        &frames[frames.len() - 2..],
        [
            SystemEvent::TreeBackfillCompleted { total: 4, .. },
            SystemEvent::TreeBackfillProgressed { .. }
        ]
    ));
    assert!(store::is_ready(&pool).await.unwrap());
    assert_eq!(c.backfill_progress(), None);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_count_moves_within_a_scope_and_never_goes_back() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let mut rx = bus.subscribe();
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;

    let progress = progress_of(&backfill_frames(&mut rx));
    for pair in progress.windows(2) {
        assert!(
            pair[0].done_milli <= pair[1].done_milli,
            "the bar went back: {progress:?}"
        );
    }
    assert!(progress.iter().all(|p| p.nodes_done <= p.nodes_total));
    assert!(
        progress
            .windows(2)
            .any(|w| w[0].done == w[1].done && w[0].done_milli < w[1].done_milli),
        "no frame moved within a scope: {progress:?}"
    );
    let last = progress.last().expect("frames");
    assert_eq!(last.done_milli, last.total as u64 * 1000);
    assert_eq!((last.nodes_done, last.nodes_total), (0, 0));
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn frames_and_snapshots_carry_the_announcement_order() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let mut rx = bus.subscribe();
    let c = compactor(&pool, &bus, deps(EchoProvider::new()));

    c.seed().await.unwrap();
    let seeded = progress_of(&backfill_frames(&mut rx));
    let snapshot = c.backfill_progress().expect("a backfill runs");
    assert_eq!(Some(snapshot.seq), seeded.last().map(|p| p.seq));

    run_to_rest(&c).await;
    let later = progress_of(&backfill_frames(&mut rx));
    assert!(later.first().is_some_and(|p| p.seq > snapshot.seq));
    let seqs: Vec<u64> = seeded.iter().chain(&later).map(|p| p.seq).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_count_says_when_a_failed_node_retries() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let mut rx = bus.subscribe();
    let c = compactor(&pool, &bus, deps(EchoProvider::failing_calls(2..4)));

    c.seed().await.unwrap();
    let outcomes = c.drain_queue().await;
    assert!(outcomes.iter().any(|(_, o)| *o == Drained::Failed));
    let progress = c.backfill_progress().expect("a backfill runs");
    assert!(progress.retrying && !progress.waiting_for_model);
    assert!(progress_of(&backfill_frames(&mut rx))
        .iter()
        .any(|p| p.retrying));
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_classic_workspace_with_nodes_reads_as_started() {
    use crate::engine::summary_tree::module::tree_backfill;
    use crate::engine::summary_tree::{Runtime, TreeBackfill};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    choose_module(&pool, &bus, "classic").await;

    assert_eq!(
        tree_backfill(&pool, &Runtime::default()).await.unwrap(),
        TreeBackfill::Off { started: true }
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_reseed_counts_the_trees_already_caught_up_as_done() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    age_events(&pool).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;

    super::super::consumer::clear_ready_flag(&pool, &bus).await;
    seed(
        &bus,
        fixture.chat,
        EventChannel::Chat,
        vec![json!({"type": "MessageReceived", "text": "one more", "mode": "human"})],
    )
    .await;
    age_events(&pool).await;

    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    c.seed().await.unwrap();
    let progress = c.backfill_progress().expect("a backfill runs");
    assert_eq!(
        (progress.done, progress.total),
        (2, 4),
        "coding and home are done, chat and the workspace are owed"
    );
    teardown_test_db(&db_name).await;
}

struct SwitchableDeps(std::sync::Mutex<Option<Arc<EchoProvider>>>);

#[async_trait::async_trait]
impl CompactorDeps for SwitchableDeps {
    async fn notify_model_down(&self, _model: &str) {}

    async fn model(&self) -> Result<CompactionModel, String> {
        let provider = self
            .0
            .lock()
            .unwrap()
            .clone()
            .ok_or("no background model")?;
        Ok(CompactionModel {
            provider,
            model: COMPACTOR_MODEL.to_string(),
            effort: None,
            deadline: std::time::Duration::from_secs(5),
            lane: TEST_LANE.to_string(),
            flex: false,
        })
    }

    fn read_artifact(&self, _path: &str, _commit: &str) -> Option<String> {
        None
    }

    async fn backfill_estimate(&self) -> Result<StartEstimate, String> {
        Err(NO_ESTIMATE.to_string())
    }
}

#[tokio::test]
async fn the_count_says_when_the_backfill_waits_on_a_model() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let mut rx = bus.subscribe();
    let switchable = Arc::new(SwitchableDeps(std::sync::Mutex::new(None)));
    let c = compactor(&pool, &bus, switchable.clone());

    c.seed().await.unwrap();
    c.drain_queue().await;
    assert!(c.backfill_progress().unwrap().waiting_for_model);
    assert!(progress_of(&backfill_frames(&mut rx))
        .iter()
        .any(|p| p.waiting_for_model));

    *switchable.0.lock().unwrap() = Some(Arc::new(EchoProvider::new()));
    run_to_rest(&c).await;
    let frames = backfill_frames(&mut rx);
    assert!(
        progress_of(&frames).iter().any(|p| !p.waiting_for_model),
        "{frames:?}"
    );
    assert!(store::is_ready(&pool).await.unwrap());
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn clearing_the_ready_flag_announces_only_a_real_reset() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let mut rx = bus.subscribe();

    super::super::consumer::clear_ready_flag(&pool, &bus).await;
    assert!(backfill_frames(&mut rx).is_empty());

    store::mark_ready(&pool).await.unwrap();
    super::super::consumer::clear_ready_flag(&pool, &bus).await;
    assert!(matches!(
        backfill_frames(&mut rx).as_slice(),
        [SystemEvent::TreeBackfillReset {}]
    ));
    assert!(!store::is_ready(&pool).await.unwrap());
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_backfill_read_follows_the_module_and_the_ready_flag() {
    use crate::engine::summary_tree::module::tree_backfill;
    use crate::engine::summary_tree::{Runtime, TreeBackfill};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let runtime = Runtime::default();
    choose_module(&pool, &bus, "classic").await;

    assert_eq!(
        tree_backfill(&pool, &runtime).await.unwrap(),
        TreeBackfill::Off { started: false }
    );
    store::mark_ready(&pool).await.unwrap();
    assert_eq!(
        tree_backfill(&pool, &runtime).await.unwrap(),
        TreeBackfill::Off { started: false },
        "Classic never reports ready"
    );
    super::super::consumer::clear_ready_flag(&pool, &bus).await;

    choose_module(&pool, &bus, "tree").await;
    assert_eq!(
        tree_backfill(&pool, &runtime).await.unwrap(),
        TreeBackfill::Running {
            progress: BackfillProgress::default()
        }
    );
    store::mark_ready(&pool).await.unwrap();
    assert_eq!(
        tree_backfill(&pool, &runtime).await.unwrap(),
        TreeBackfill::Ready { filling: None }
    );
    teardown_test_db(&db_name).await;
}

#[test]
fn the_progress_frame_carries_the_rest_shape() {
    use crate::engine::summary_tree::TreeBackfill;
    let progress = BackfillProgress {
        done: 2,
        total: 5,
        done_milli: 2_500,
        nodes_done: 3,
        nodes_total: 6,
        waiting_for_model: true,
        retrying: false,
        spend_cap_held_until: None,
        spend_cap_resets_at: None,
        failing_model: Some(COMPACTOR_MODEL.to_string()),
        ready: false,
        spent_usd: Some(1.25),
        cap_usd: Some(3.0),
        next_cap_usd: Some(4.0),
        held: false,
        unpriced_model: Some("my-local-model".to_string()),
        seq: 7,
    };
    let rest = serde_json::to_value(TreeBackfill::Running {
        progress: progress.clone(),
    })
    .unwrap();
    let frame = serde_json::to_value(SystemEvent::TreeBackfillProgressed { progress }).unwrap();
    assert_eq!(rest["state"], "running");
    assert_eq!(rest["progress"], frame["data"]["progress"]);
}

#[test]
fn a_frame_from_before_the_failing_model_still_parses() {
    let old = json!({
        "done": 1, "total": 2, "done_milli": 1_000, "nodes_done": 0, "nodes_total": 0,
        "waiting_for_model": false, "retrying": true, "ready": false, "spent_usd": null,
        "cap_usd": null, "next_cap_usd": null, "held": false, "seq": 3
    });
    let progress: BackfillProgress = serde_json::from_value(old).unwrap();
    assert_eq!(progress.failing_model, None);
    assert!(progress.retrying);
}

#[tokio::test]
async fn the_estimate_counts_the_trees_the_compactor_builds() {
    use crate::engine::summary_tree::estimate;
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;

    let counts = estimate::counts(&pool).await.unwrap();
    assert_eq!(counts.threads.len(), 2, "the quiet trigger run has no tree");
    assert_eq!(
        counts.workspace.all.count,
        workspace_log(&pool).await.leaves.len() as u64
    );
    assert_eq!(counts.built, 0);
    let no_history = estimate::Measured::default();
    let before = estimate::estimate(
        &counts,
        &no_history,
        &crate::llm::model_registry::empty(),
        &crate::llm::model_registry::ProviderKind::ALL,
    );
    assert!(before.calls.low > 0 && before.calls.low <= before.calls.high);
    assert!(before
        .costs
        .iter()
        .all(|c| c.by_effort.iter().all(|e| e.backfill_usd.high > 0.0)));

    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    let after = estimate::estimate(
        &estimate::counts(&pool).await.unwrap(),
        &no_history,
        &crate::llm::model_registry::empty(),
        &crate::llm::model_registry::ProviderKind::ALL,
    );
    assert!(
        after.calls.high < before.calls.high,
        "{after:?} vs {before:?}"
    );
    teardown_test_db(&db_name).await;
}

struct ProviderDeps(Arc<dyn LlmProvider>);

#[async_trait::async_trait]
impl CompactorDeps for ProviderDeps {
    async fn notify_model_down(&self, _model: &str) {}

    async fn model(&self) -> Result<CompactionModel, String> {
        Ok(CompactionModel {
            provider: self.0.clone(),
            model: COMPACTOR_MODEL.to_string(),
            effort: None,
            deadline: Duration::from_secs(30),
            lane: TEST_LANE.to_string(),
            flex: false,
        })
    }

    fn read_artifact(&self, path: &str, _commit: &str) -> Option<String> {
        (path == "notes/plan.md").then(|| "A line of the plan. ".repeat(40))
    }

    async fn backfill_estimate(&self) -> Result<StartEstimate, String> {
        Err(NO_ESTIMATE.to_string())
    }
}

struct HashingProvider {
    salt: u64,
}

#[async_trait::async_trait]
impl LlmProvider for HashingProvider {
    async fn chat(
        &self,
        messages: Vec<Message>,
        _tools: Vec<crate::llm::provider::ToolDefinition>,
        _selection: crate::llm::ModelSelection<'_>,
        system_prompt: Option<&str>,
        _on_token: Option<crate::llm::provider::TokenCallback>,
        _call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, Box<dyn std::error::Error + Send + Sync>> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for message in &messages {
            message.content.as_text().hash(&mut hasher);
        }
        system_prompt.hash(&mut hasher);
        let digest = hasher.finish();
        tokio::time::sleep(Duration::from_millis((digest ^ self.salt) % 20)).await;
        Ok(line_response(format!("line {digest:016x}")))
    }

    fn default_model(&self) -> &str {
        "hashing-model"
    }
}

async fn build_in_order(
    pool: &PgPool,
    bus: &EventBus,
    order: &[SummaryScope],
    salt: u64,
) -> Snapshot {
    drop_every_node(pool).await;
    let model = Arc::new(HashingProvider { salt });
    let c = compactor(pool, bus, Arc::new(ProviderDeps(model)));
    for scope in order {
        c.mark_dirty(*scope, false);
    }
    drain_to_rest(&c).await;
    snapshot(pool).await
}

#[tokio::test]
async fn a_tree_is_the_same_whichever_order_its_scope_was_queued() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let (chat, coding) = (
        SummaryScope::Thread(fixture.chat),
        SummaryScope::Thread(fixture.coding),
    );

    let oldest_first =
        build_in_order(&pool, &bus, &[chat, coding, SummaryScope::Workspace], 1).await;
    let newest_first =
        build_in_order(&pool, &bus, &[SummaryScope::Workspace, coding, chat], 7).await;
    assert!(
        oldest_first
            .iter()
            .filter(|n| n.4.starts_with("line "))
            .count()
            > 5,
        "the fixture makes model calls in every tree"
    );
    assert_eq!(oldest_first, newest_first);
    assert_every_scope_complete(&pool, &fixture).await;

    teardown_test_db(&db_name).await;
}

async fn make_old(pool: &PgPool, thread: Uuid) {
    sqlx::query(
        "UPDATE thread_summaries SET last_activity = now() - interval '30 days' \
         WHERE thread_id = $1",
    )
    .bind(thread)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn the_workspace_is_ready_before_an_old_thread_is_built() {
    use crate::engine::summary_tree::module::tree_backfill;
    use crate::engine::summary_tree::recall;
    use crate::engine::summary_tree::view::NodeId;
    use crate::engine::summary_tree::{Runtime, TreeBackfill};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    make_old(&pool, fixture.coding).await;
    choose_module(&pool, &bus, "tree").await;
    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    let runtime = Runtime::default();
    runtime.set(c.clone());

    c.seed().await.unwrap();
    let (chat, home, coding) = (
        SummaryScope::Thread(fixture.chat),
        SummaryScope::Thread(fixture.home),
        SummaryScope::Thread(fixture.coding),
    );
    assert_eq!(
        c.queued(),
        vec![SummaryScope::Workspace, chat, home, coding]
    );

    assert_eq!(
        c.drain_next().await.map(|d| d.0),
        Some(SummaryScope::Workspace)
    );
    assert_eq!(c.drain_next().await.map(|d| d.0), Some(chat));
    assert!(
        !store::is_ready(&pool).await.unwrap(),
        "the recent home thread is not built yet"
    );
    assert_eq!(c.drain_next().await.map(|d| d.0), Some(home));
    assert!(store::is_ready(&pool).await.unwrap());
    let filling = BackfillProgress {
        done: 3,
        total: 4,
        done_milli: 3_000,
        ready: true,
        ..BackfillProgress::default()
    };
    let TreeBackfill::Ready {
        filling: Some(read),
    } = tree_backfill(&pool, &runtime).await.unwrap()
    else {
        panic!("a ready backfill still filling in");
    };
    assert_eq!(
        read,
        BackfillProgress {
            seq: read.seq,
            ..filling
        }
    );

    let whole = NodeId {
        scope: coding,
        addr: NodeAddr { start: 0, span: 4 },
    };
    let lines = recall::zoom(&pool, whole, 2, &|_, _| None).await.unwrap();
    assert!(
        lines.iter().any(|l| l.text
            == format!(
                "{}: fix the parser",
                crate::engine::summary_tree::log::EntryKind::Prompt(
                    crate::engine::thread_events::ActorMode::Human
                )
                .as_str()
            )),
        "{lines:?}"
    );

    assert_eq!(c.drain_next().await.map(|d| d.0), Some(coding));
    assert_eq!(
        tree_backfill(&pool, &runtime).await.unwrap(),
        TreeBackfill::Ready { filling: None }
    );
    assert_every_scope_complete(&pool, &fixture).await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_restart_after_early_ready_keeps_the_flag_and_keeps_filling() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    make_old(&pool, fixture.coding).await;
    let first = compactor(&pool, &bus, deps(EchoProvider::new()));
    first.seed().await.unwrap();
    for _ in 0..3 {
        first.drain_next().await;
    }
    assert!(store::is_ready(&pool).await.unwrap());
    drop(first);

    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    c.seed().await.unwrap();
    let progress = c.backfill_progress().expect("the old thread is still owed");
    assert_eq!(
        (progress.done, progress.total, progress.ready),
        (3, 4, true)
    );
    assert!(store::is_ready(&pool).await.unwrap());

    run_to_rest(&c).await;
    assert_eq!(c.backfill_progress(), None);
    assert!(store::is_ready(&pool).await.unwrap());
    assert_every_scope_complete(&pool, &fixture).await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_re_seed_never_takes_a_built_scope_back_out_of_the_count() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    c.seed().await.unwrap();
    assert_eq!(
        c.drain_next().await.map(|d| d.0),
        Some(SummaryScope::Workspace)
    );
    let (built, _) = c.drain_next().await.expect("a thread drains");
    let SummaryScope::Thread(built) = built else {
        panic!("the workspace drained once already");
    };
    let before = c.backfill_progress().expect("a backfill runs").done;

    seed(
        &bus,
        built,
        EventChannel::Chat,
        vec![json!({"type": "MessageReceived", "text": SHORT_USER_TEXT, "mode": "human"})],
    )
    .await;
    c.seed().await.unwrap();

    let after = c.backfill_progress().expect("a backfill runs").done;
    assert!(after >= before, "done went from {before} to {after}");
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_re_seed_after_the_workspace_is_built_still_sets_the_flag() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    make_old(&pool, fixture.coding).await;
    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    c.seed().await.unwrap();
    assert_eq!(
        c.drain_next().await.map(|d| d.0),
        Some(SummaryScope::Workspace)
    );
    assert_eq!(
        c.drain_next().await.map(|d| d.0),
        Some(SummaryScope::Thread(fixture.chat))
    );

    make_old(&pool, fixture.home).await;
    c.seed().await.unwrap();
    while c.drain_next().await.is_some() {}

    assert!(store::is_ready(&pool).await.unwrap());
    teardown_test_db(&db_name).await;
}

struct HeldProvider {
    held: tokio::sync::watch::Sender<usize>,
    open: tokio::sync::watch::Sender<bool>,
}

impl Default for HeldProvider {
    fn default() -> Self {
        Self {
            held: tokio::sync::watch::Sender::new(0),
            open: tokio::sync::watch::Sender::new(false),
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for HeldProvider {
    async fn chat(
        &self,
        _messages: Vec<Message>,
        _tools: Vec<crate::llm::provider::ToolDefinition>,
        _selection: crate::llm::ModelSelection<'_>,
        _system_prompt: Option<&str>,
        _on_token: Option<crate::llm::provider::TokenCallback>,
        _call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, Box<dyn std::error::Error + Send + Sync>> {
        let _holding = Holding::new(&self.held);
        self.open
            .subscribe()
            .wait_for(|open| *open)
            .await
            .expect("the sender lives in self");
        Ok(line_response("a line".to_string()))
    }

    fn default_model(&self) -> &str {
        "held-model"
    }
}

struct Holding<'a>(&'a tokio::sync::watch::Sender<usize>);

impl<'a> Holding<'a> {
    fn new(held: &'a tokio::sync::watch::Sender<usize>) -> Self {
        held.send_modify(|n| *n += 1);
        Self(held)
    }
}

impl Drop for Holding<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

#[tokio::test]
async fn a_backfill_runs_many_calls_at_once() {
    use crate::engine::summary_tree::limit::START_LIMIT;
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for i in 0..48 {
        seed(
            &bus,
            Uuid::new_v4(),
            EventChannel::Chat,
            vec![
                json!({"type": "MessageReceived", "mode": "human",
                       "text": format!("request {i}: {}", "a long paste. ".repeat(50))}),
                json!({"type": "ResponseGenerated", "text": "ok"}),
            ],
        )
        .await;
    }
    age_events(&pool).await;
    let model = Arc::new(HeldProvider::default());
    let c = compactor(&pool, &bus, Arc::new(ProviderDeps(model.clone())));

    c.start();
    let mut held = model.held.subscribe();
    let filled = tokio::time::timeout(
        Duration::from_secs(60),
        held.wait_for(|n| *n >= START_LIMIT),
    )
    .await
    .is_ok();
    assert!(filled, "only {} calls ran at once", *model.held.borrow());
    assert_eq!(c.lane(TEST_LANE).in_flight(), START_LIMIT);

    model.open.send_replace(true);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !store::is_ready(&pool).await.unwrap() {
        assert!(std::time::Instant::now() < deadline, "the backfill stalled");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    c.pause();
    teardown_test_db(&db_name).await;
}

#[derive(Default)]
struct RateLimitedOnce {
    refused: AtomicBool,
}

#[async_trait::async_trait]
impl LlmProvider for RateLimitedOnce {
    async fn chat(
        &self,
        _messages: Vec<Message>,
        _tools: Vec<crate::llm::provider::ToolDefinition>,
        _selection: crate::llm::ModelSelection<'_>,
        _system_prompt: Option<&str>,
        _on_token: Option<crate::llm::provider::TokenCallback>,
        _call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, Box<dyn std::error::Error + Send + Sync>> {
        if !self.refused.swap(true, Ordering::SeqCst) {
            return Err("API error 429: rate limit exceeded".into());
        }
        Ok(line_response("a line".to_string()))
    }

    fn default_model(&self) -> &str {
        "rate-limited-model"
    }
}

#[tokio::test]
async fn a_rate_limited_call_halves_its_lane() {
    use crate::engine::summary_tree::limit::START_LIMIT;
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let c = compactor(
        &pool,
        &bus,
        Arc::new(ProviderDeps(Arc::new(RateLimitedOnce::default()))),
    );
    c.seed().await.unwrap();
    let outcomes = c.drain_queue().await;
    assert!(outcomes.iter().any(|(_, o)| *o == Drained::Failed));
    let limit = c.lane(TEST_LANE).limit();
    assert!(
        (START_LIMIT / 2..START_LIMIT).contains(&limit),
        "the lane holds {limit}"
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_live_scope_comes_back_urgent_after_the_horizon() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    run_to_rest(&c).await;
    assert!(store::is_ready(&pool).await.unwrap());

    seed(
        &bus,
        fixture.chat,
        EventChannel::Chat,
        vec![json!({"type": "MessageReceived", "text": "one more", "mode": "human"})],
    )
    .await;
    c.mark_dirty(SummaryScope::Thread(fixture.coding), false);
    c.mark_dirty(SummaryScope::Thread(fixture.chat), true);
    assert_eq!(
        c.drain_next().await.map(|d| d.0),
        Some(SummaryScope::Thread(fixture.chat))
    );
    tokio::time::sleep(Duration::from_secs(HORIZON_SECS as u64) + Duration::from_millis(500)).await;
    assert_eq!(c.front(), Some((SummaryScope::Thread(fixture.chat), true)));
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_backfills_workspace_drain_is_never_urgent() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    c.seed().await.unwrap();
    c.mark_dirty(SummaryScope::Workspace, true);
    assert_eq!(c.front(), Some((SummaryScope::Workspace, false)));

    run_to_rest(&c).await;
    c.mark_dirty(SummaryScope::Workspace, true);
    assert_eq!(c.front(), Some((SummaryScope::Workspace, true)));
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_live_only_worker_reaches_past_the_backfills_workspace() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    c.seed().await.unwrap();
    c.mark_dirty(SummaryScope::Thread(fixture.coding), true);
    c.mark_dirty(SummaryScope::Workspace, true);
    assert_eq!(c.front(), Some((SummaryScope::Workspace, false)));
    assert_eq!(
        c.pop_live(),
        Some((SummaryScope::Thread(fixture.coding), true))
    );
    teardown_test_db(&db_name).await;
}

#[derive(Default)]
struct RecordingProvider {
    requests: std::sync::Mutex<Vec<crate::llm::provider::MessageContent>>,
}

#[async_trait::async_trait]
impl LlmProvider for RecordingProvider {
    async fn chat(
        &self,
        messages: Vec<Message>,
        _tools: Vec<crate::llm::provider::ToolDefinition>,
        _selection: crate::llm::ModelSelection<'_>,
        _system_prompt: Option<&str>,
        _on_token: Option<crate::llm::provider::TokenCallback>,
        _call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, Box<dyn std::error::Error + Send + Sync>> {
        let mut requests = self.requests.lock().unwrap();
        requests.push(messages[0].content.clone());
        Ok(line_response(format!("written line {}", requests.len())))
    }

    fn default_model(&self) -> &str {
        "recording-model"
    }
}

#[tokio::test]
async fn a_call_reads_only_built_lines_as_its_view() {
    use crate::llm::provider::{ContentBlock, MessageContent};

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let turns = (0..8).flat_map(|i| {
        [
            json!({"type": "MessageReceived", "mode": "human", "text": format!("Step {i}: {}", "check the door. ".repeat(40))}),
            json!({"type": "ToolCalled", "name": "read_file", "args": {"path": format!("door-{i}.md")}}),
            json!({"type": "ToolResult", "name": "read_file", "result": "a door note. ".repeat(60)}),
            json!({"type": "ResponseGenerated", "text": format!("Step {i} done. {}", "Checked. ".repeat(70))}),
        ]
    });
    seed(&bus, fixture.chat, EventChannel::Chat, turns.collect()).await;
    age_events(&pool).await;
    let model = Arc::new(RecordingProvider::default());
    let c = compactor(&pool, &bus, Arc::new(ProviderDeps(model.clone())));
    run_to_rest(&c).await;
    assert_every_scope_complete(&pool, &fixture).await;

    let mut built = std::collections::HashSet::new();
    for scope in [
        SummaryScope::Workspace,
        SummaryScope::Thread(fixture.chat),
        SummaryScope::Thread(fixture.coding),
    ] {
        for node in store::load_nodes(&pool, scope).await.unwrap().values() {
            built.insert(crate::engine::summary_tree::prompt::flatten(&node.text));
        }
    }
    let requests = model.requests.lock().unwrap().clone();
    let mut marked = 0;
    for request in &requests {
        let MessageContent::Blocks(blocks) = request else {
            panic!("a compactor request is blocks");
        };
        marked += blocks
            .iter()
            .filter(|b| matches!(b, ContentBlock::MemoryView { .. }))
            .count();
        let text = request.as_text();
        if text.contains("<input>\nturn: [") {
            continue;
        }
        let Some((_, rest)) = text.split_once("<chat>\n") else {
            continue;
        };
        let (chat, _) = rest.split_once("</chat>").expect("a closed view");
        for line in chat.lines().filter(|l| !l.is_empty()) {
            assert!(built.contains(line), "{line:?} is no built line");
        }
    }
    assert!(marked > 0, "some view is long enough to carry a mark");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_drain_rederives_verbatim_nodes_with_retired_tags() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    run_to_rest(&c).await;
    let built = snapshot(&pool).await;

    let aged = sqlx::query(
        "UPDATE summary_tree_nodes SET text = regexp_replace(text, \
           '(^|\\n)prompt \\(human\\): ', '\\1user: ', 'g') \
         WHERE model IS NULL AND text ~ '(^|\\n)prompt \\(human\\): '",
    )
    .execute(&pool)
    .await
    .unwrap()
    .rows_affected();
    assert!(aged > 0, "the fixture holds verbatim prompt nodes");
    let model_written: Vec<(String, i64, i64, String)> = sqlx::query_as(
        "SELECT scope, start, span, text FROM summary_tree_nodes WHERE model IS NOT NULL ORDER BY 1, 2, 3",
    )
    .fetch_all(&pool)
    .await
    .unwrap();

    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    c.mark_dirty(SummaryScope::Workspace, false);
    for id in [fixture.chat, fixture.coding, fixture.home] {
        c.mark_dirty(SummaryScope::Thread(id), false);
    }
    run_to_rest(&c).await;

    assert_eq!(
        snapshot(&pool).await,
        built,
        "every node is what it was before"
    );
    let after: Vec<(String, i64, i64, String)> = sqlx::query_as(
        "SELECT scope, start, span, text FROM summary_tree_nodes WHERE model IS NOT NULL ORDER BY 1, 2, 3",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(after, model_written, "no model-written line changed");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_outgrown_agent_prompt_is_rebuilt_with_the_lines_above_it() {
    use crate::engine::summary_tree::log::EntryKind;
    use crate::engine::thread_events::ActorMode;

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let retired = "user: ";
    let text = "a".repeat(NODE_BYTES - retired.len() - 2);
    let agent = EntryKind::Prompt(ActorMode::Agent).as_str();
    assert!(format!("{agent}: {text}").len() > NODE_BYTES);
    let ids = seed(
        &bus,
        fixture.chat,
        EventChannel::Chat,
        vec![
            json!({"type": "MessageReceived", "mode": "agent", "text": text}),
            json!({"type": "ResponseGenerated", "text": "ok"}),
        ],
    )
    .await;
    age_events(&pool).await;
    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    run_to_rest(&c).await;

    let scope = SummaryScope::Thread(fixture.chat).as_db();
    sqlx::query(
        "UPDATE summary_tree_nodes SET text = $3, model = NULL \
         WHERE scope = $1 AND span = 1 AND source_event_id = $2",
    )
    .bind(&scope)
    .bind(ids[0])
    .bind(format!("{retired}{text}"))
    .execute(&pool)
    .await
    .unwrap();

    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    c.mark_dirty(SummaryScope::Thread(fixture.chat), false);
    run_to_rest(&c).await;

    let (leaf_text, model): (String, Option<String>) = sqlx::query_as(
        "SELECT text, model FROM summary_tree_nodes \
         WHERE scope = $1 AND span = 1 AND source_event_id = $2",
    )
    .bind(&scope)
    .bind(ids[0])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(model.is_some(), "a model wrote the leaf again");
    assert!(!leaf_text.starts_with(retired), "{leaf_text}");
    let len = thread_len(&pool, fixture.chat).await;
    assert_complete(&pool, SummaryScope::Thread(fixture.chat), len).await;

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_outgrown_merge_over_an_agent_prompt_is_rebuilt() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let mut events = Vec::new();
    if thread_len(&pool, fixture.chat).await % 2 == 1 {
        events.push(json!({"type": "MessageReceived", "mode": "human", "text": "next"}));
    }
    let (asked, answered) = ("b".repeat(245), "c".repeat(245));
    events.push(json!({"type": "MessageReceived", "mode": "agent", "text": asked}));
    events.push(json!({"type": "ResponseGenerated", "text": answered}));
    seed(&bus, fixture.chat, EventChannel::Chat, events).await;
    age_events(&pool).await;
    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    run_to_rest(&c).await;

    let len = thread_len(&pool, fixture.chat).await;
    let pair = NodeAddr {
        start: len - 2,
        span: 2,
    };
    let scope = SummaryScope::Thread(fixture.chat);
    let old = [format!("user: {asked}"), format!("talk: {answered}")];
    for (i, text) in old.iter().enumerate() {
        sqlx::query(
            "UPDATE summary_tree_nodes SET text = $4, model = NULL \
             WHERE scope = $1 AND span = $2 AND start = $3",
        )
        .bind(scope.as_db())
        .bind(1i64)
        .bind((pair.start + i as u64) as i64)
        .bind(text)
        .execute(&pool)
        .await
        .unwrap();
    }
    let joined = old.join("\n");
    assert!(
        joined.len() <= NODE_BYTES,
        "the pair fit a node before the rename"
    );
    sqlx::query(
        "UPDATE summary_tree_nodes SET text = $4, model = NULL \
         WHERE scope = $1 AND span = $2 AND start = $3",
    )
    .bind(scope.as_db())
    .bind(pair.span as i64)
    .bind(pair.start as i64)
    .bind(&joined)
    .execute(&pool)
    .await
    .unwrap();

    let c = compactor(&pool, &bus, deps(EchoProvider::new()));
    c.mark_dirty(scope, false);
    run_to_rest(&c).await;

    let nodes = store::load_nodes(&pool, scope).await.unwrap();
    assert!(
        nodes[&pair].model.is_some(),
        "a model wrote the merge again"
    );
    assert!(
        !nodes[&pair].text.contains("user: "),
        "{}",
        nodes[&pair].text
    );
    assert_complete(&pool, scope, len).await;

    teardown_test_db(&db_name).await;
}

const PRICED_MODEL: &str = "gpt-6.2-sol";
const FLEX_MODEL: &str = "gpt-6.1-sol";

fn call_usd_on(model: &str, tier: Option<crate::llm::ServiceTier>) -> f64 {
    let answer = line_response(String::new()).usage.unwrap_or_default();
    let tokens = crate::engine::summary_tree::compactor_models::Tokens {
        input: f64::from(answer.input_tokens),
        output: f64::from(answer.output_tokens),
        ..Default::default()
    };
    let price = crate::llm::model_prices::shipped_price_of(model).expect("priced");
    crate::engine::summary_tree::compactor_models::call_usd(price, tokens, tier)
}

struct PricedDeps {
    provider: Arc<EchoProvider>,
    model: &'static str,
    cap_usd: f64,
    flex: bool,
}

#[async_trait::async_trait]
impl CompactorDeps for PricedDeps {
    async fn notify_model_down(&self, _model: &str) {}

    async fn model(&self) -> Result<CompactionModel, String> {
        Ok(CompactionModel {
            provider: self.provider.clone(),
            model: self.model.to_string(),
            effort: Some(COMPACTOR_EFFORT.to_string()),
            deadline: Duration::from_secs(5),
            lane: TEST_LANE.to_string(),
            flex: self.flex,
        })
    }

    fn read_artifact(&self, _path: &str, _commit: &str) -> Option<String> {
        None
    }

    async fn backfill_estimate(&self) -> Result<StartEstimate, String> {
        use crate::engine::summary_tree::{Bounds, EffortCost};
        Ok(StartEstimate {
            model: self.model.to_string(),
            effort: Some(COMPACTOR_EFFORT.to_string()),
            calls: Bounds { low: 1, high: 50 },
            cost: Some(EffortCost {
                effort: COMPACTOR_EFFORT.to_string(),
                usable_secs: Bounds::default(),
                complete_secs: Bounds::default(),
                backfill_usd: Bounds {
                    low: 0.5,
                    high: 2.0,
                },
                backfill_usd_central: 1.0,
                daily_usd: Bounds::default(),
                daily_usd_central: 0.0,
                turn_usd: Bounds::default(),
                turn_usd_central: 0.0,
                cap_usd: self.cap_usd,
            }),
        })
    }
}

fn priced(provider: &Arc<EchoProvider>, cap_usd: f64) -> Arc<PricedDeps> {
    Arc::new(PricedDeps {
        provider: provider.clone(),
        model: PRICED_MODEL,
        cap_usd,
        flex: false,
    })
}

fn priced_on_flex(provider: &Arc<EchoProvider>, cap_usd: f64) -> Arc<PricedDeps> {
    Arc::new(PricedDeps {
        provider: provider.clone(),
        model: FLEX_MODEL,
        cap_usd,
        flex: true,
    })
}

async fn count_events(pool: &PgPool, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = $1")
        .bind(event_type)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn newest_data(pool: &PgPool, event_type: &str) -> serde_json::Value {
    sqlx::query_scalar(
        "SELECT payload->'data' FROM events WHERE event_type = $1 ORDER BY sequence DESC LIMIT 1",
    )
    .bind(event_type)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_backfill_opens_one_episode_and_closes_it_with_what_it_spent() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let c = compactor(&pool, &bus, priced(&provider, 100.0));

    c.seed().await.unwrap();
    run_to_rest(&c).await;
    c.seed().await.unwrap();

    assert_eq!(count_events(&pool, "TreeBackfillStarted").await, 1);
    let started = newest_data(&pool, "TreeBackfillStarted").await;
    assert_eq!(started["cap_usd"], 100.0);
    assert_eq!(started["estimate"]["model"], PRICED_MODEL);
    assert_eq!(count_events(&pool, "TreeBackfillEnded").await, 1);
    let calls = provider.calls.load(Ordering::SeqCst) as f64;
    assert!(calls > 0.0);
    let spent = newest_data(&pool, "TreeBackfillEnded").await["spent_usd"]
        .as_f64()
        .unwrap();
    assert!(
        (spent - calls * call_usd_on(PRICED_MODEL, None)).abs() < 1e-9,
        "spent {spent} for {calls} calls"
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_backfill_with_no_estimate_runs_uncapped() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    assert_eq!(count_events(&pool, "TreeBackfillStarted").await, 0);
    assert_every_scope_complete(&pool, &fixture).await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_backfill_holds_at_its_cap_until_a_raise() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let c = compactor(
        &pool,
        &bus,
        priced(&provider, call_usd_on(PRICED_MODEL, None) / 2.0),
    );

    run_to_rest(&c).await;
    let progress = c
        .backfill_progress()
        .expect("the backfill is held, not done");
    assert!(progress.held, "{progress:?}");
    assert!(progress.spent_usd.unwrap() >= progress.cap_usd.unwrap());
    assert!(progress.next_cap_usd.unwrap() > progress.spent_usd.unwrap());
    assert!(!store::is_ready(&pool).await.unwrap());
    assert_eq!(count_events(&pool, "TreeBackfillCapReached").await, 1);
    let held_calls = provider.calls.load(Ordering::SeqCst);
    drain_to_rest(&c).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), held_calls);

    bus.emit(BusEvent::System(SystemEvent::TreeBackfillCapRaised {
        cap_usd: 100.0,
        actor: None,
    }))
    .await
    .unwrap();
    c.cap_raised().await;
    drain_to_rest(&c).await;
    assert_every_scope_complete(&pool, &fixture).await;
    assert!(store::is_ready(&pool).await.unwrap());
    assert_eq!(count_events(&pool, "TreeBackfillEnded").await, 1);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_restart_keeps_a_held_backfill_held() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let first = Arc::new(EchoProvider::new());
    run_to_rest(&compactor(
        &pool,
        &bus,
        priced(&first, call_usd_on(PRICED_MODEL, None) / 2.0),
    ))
    .await;
    assert_eq!(count_events(&pool, "TreeBackfillCapReached").await, 1);

    let second = Arc::new(EchoProvider::new());
    let restarted = compactor(
        &pool,
        &bus,
        priced(&second, call_usd_on(PRICED_MODEL, None) / 2.0),
    );
    run_to_rest(&restarted).await;
    assert_eq!(second.calls.load(Ordering::SeqCst), 0);
    assert!(restarted.backfill_progress().unwrap().held);
    assert_eq!(count_events(&pool, "TreeBackfillCapReached").await, 1);
    assert_eq!(count_events(&pool, "TreeBackfillStarted").await, 1);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn live_work_goes_on_while_the_backfill_is_held() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let c = compactor(
        &pool,
        &bus,
        priced(&provider, call_usd_on(PRICED_MODEL, None) / 2.0),
    );
    run_to_rest(&c).await;
    assert!(c.backfill_progress().unwrap().held);

    let fresh = Uuid::new_v4();
    seed(
        &bus,
        fresh,
        EventChannel::Chat,
        vec![
            json!({"type": "MessageReceived", "mode": "human",
                   "text": format!("a new question {}", "with detail. ".repeat(60))}),
            json!({"type": "ResponseGenerated", "text": "answered"}),
        ],
    )
    .await;
    age_events(&pool).await;
    let before = provider.calls.load(Ordering::SeqCst);
    c.mark_dirty(SummaryScope::Thread(fresh), true);
    drain_to_rest(&c).await;
    assert!(provider.calls.load(Ordering::SeqCst) > before);
    assert_complete(
        &pool,
        SummaryScope::Thread(fresh),
        thread_len(&pool, fresh).await,
    )
    .await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn backfill_calls_ask_for_flex_and_cost_the_flex_rate() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    run_to_rest(&compactor(&pool, &bus, priced_on_flex(&provider, 100.0))).await;

    let tiers = provider.tiers.lock().unwrap().clone();
    assert!(!tiers.is_empty());
    assert!(
        tiers
            .iter()
            .all(|t| *t == Some(crate::llm::ServiceTier::Flex)),
        "{tiers:?}"
    );
    let calls = provider.calls.load(Ordering::SeqCst) as f64;
    let spent = newest_data(&pool, "TreeBackfillEnded").await["spent_usd"]
        .as_f64()
        .unwrap();
    let flex_call = call_usd_on(FLEX_MODEL, Some(crate::llm::ServiceTier::Flex));
    assert!(
        flex_call < call_usd_on(FLEX_MODEL, None),
        "Flex is discounted"
    );
    assert!(
        (spent - calls * flex_call).abs() < 1e-9,
        "{spent} for {calls} calls"
    );
    let flex_captures: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE event_type = 'ContextCaptured' \
         AND payload->'usage'->>'service_tier' = 'flex'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        flex_captures as f64, calls,
        "every capture records its tier"
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn compactor_calls_write_the_cache_only_at_their_marks() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    run_to_rest(&compactor(&pool, &bus, deps_with(provider.clone()))).await;
    let modes = provider.cache_modes.lock().unwrap().clone();
    assert!(!modes.is_empty());
    assert!(
        modes.iter().all(|m| *m == crate::llm::CacheMode::Explicit),
        "{modes:?}"
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn live_calls_stay_on_the_standard_tier() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let c = compactor(&pool, &bus, priced_on_flex(&provider, 100.0));
    run_to_rest(&c).await;
    provider.tiers.lock().unwrap().clear();

    seed(
        &bus,
        fixture.chat,
        EventChannel::Chat,
        vec![json!({"type": "MessageReceived", "mode": "human",
                    "text": format!("live {}", "and long. ".repeat(80))})],
    )
    .await;
    age_events(&pool).await;
    c.mark_dirty(SummaryScope::Thread(fixture.chat), true);
    drain_to_rest(&c).await;
    let tiers = provider.tiers.lock().unwrap().clone();
    assert!(!tiers.is_empty(), "the live entry cost a call");
    assert!(tiers.iter().all(Option::is_none), "{tiers:?}");
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_node_refused_flex_twice_runs_on_the_standard_tier() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider {
        refuse_flex: true,
        ..EchoProvider::new()
    });
    let c = compactor(&pool, &bus, priced_on_flex(&provider, 100.0));
    c.seed().await.unwrap();
    for _ in 0..3 {
        c.drain_queue().await;
        for scope in [
            SummaryScope::Workspace,
            SummaryScope::Thread(fixture.chat),
            SummaryScope::Thread(fixture.coding),
            SummaryScope::Thread(fixture.home),
        ] {
            c.mark_dirty(scope, false);
        }
    }
    drain_to_rest(&c).await;
    assert_every_scope_complete(&pool, &fixture).await;
    let tiers = provider.tiers.lock().unwrap().clone();
    assert!(tiers.contains(&Some(crate::llm::ServiceTier::Flex)));
    assert!(tiers.contains(&None), "{tiers:?}");
    teardown_test_db(&db_name).await;
}

struct LateEstimateDeps {
    priced: PricedDeps,
    failed_once: AtomicBool,
}

#[async_trait::async_trait]
impl CompactorDeps for LateEstimateDeps {
    async fn notify_model_down(&self, _model: &str) {}

    async fn model(&self) -> Result<CompactionModel, String> {
        self.priced.model().await
    }

    fn read_artifact(&self, path: &str, commit: &str) -> Option<String> {
        self.priced.read_artifact(path, commit)
    }

    async fn backfill_estimate(&self) -> Result<StartEstimate, String> {
        if !self.failed_once.swap(true, Ordering::SeqCst) {
            return Err("no background model yet".to_string());
        }
        self.priced.backfill_estimate().await
    }
}

#[tokio::test]
async fn an_episode_that_failed_to_open_at_seed_opens_before_the_first_call() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let deps = Arc::new(LateEstimateDeps {
        priced: PricedDeps {
            provider: provider.clone(),
            model: PRICED_MODEL,
            cap_usd: call_usd_on(PRICED_MODEL, None) / 2.0,
            flex: false,
        },
        failed_once: AtomicBool::new(false),
    });
    let c = compactor(&pool, &bus, deps);
    c.seed().await.unwrap();
    assert_eq!(count_events(&pool, "TreeBackfillStarted").await, 0);

    drain_to_rest(&c).await;
    assert_eq!(count_events(&pool, "TreeBackfillStarted").await, 1);
    assert!(
        c.backfill_progress().unwrap().held,
        "the late episode caps it"
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_unpriced_episode_shows_no_spend() {
    use crate::engine::summary_tree::Bounds;
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let deps = Arc::new(TestDeps {
        provider: Some(Arc::new(EchoProvider::new())),
        artifacts: Vec::new(),
        estimate: Some(StartEstimate {
            model: COMPACTOR_MODEL.to_string(),
            effort: None,
            calls: Bounds { low: 1, high: 10 },
            cost: None,
        }),
    });
    let c = compactor(&pool, &bus, deps);
    c.seed().await.unwrap();
    assert_eq!(c.backfill_progress().unwrap().spent_usd, None);
    drain_to_rest(&c).await;
    let ended = newest_data(&pool, "TreeBackfillEnded").await;
    assert!(ended.get("spent_usd").is_none(), "{ended}");
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_seed_with_nothing_owed_closes_the_open_episode() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let c = compactor(&pool, &bus, priced(&provider, 100.0));
    run_to_rest(&c).await;
    assert_eq!(count_events(&pool, "TreeBackfillEnded").await, 1);
    age_events(&pool).await;
    run_to_rest(&c).await;

    let stray = PricedDeps {
        provider: provider.clone(),
        model: PRICED_MODEL,
        cap_usd: 100.0,
        flex: false,
    };
    bus.emit(BusEvent::System(SystemEvent::TreeBackfillStarted {
        estimate: stray.backfill_estimate().await.unwrap(),
        cap_usd: Some(100.0),
        actor: None,
    }))
    .await
    .unwrap();
    c.seed().await.unwrap();
    assert_eq!(count_events(&pool, "TreeBackfillEnded").await, 2);
    assert_eq!(c.backfill_progress(), None);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn unattended_writes_leave_an_existing_legacy_tree_untouched() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    let before = snapshot(&pool).await;
    let leaves_before: Vec<_> = workspace_log(&pool)
        .await
        .leaves
        .iter()
        .map(|l| l.event_id())
        .collect();
    bus.emit(BusEvent::System(SystemEvent::artifact_change(
        false,
        "notes/scheduled.md".into(),
        "c3".into(),
        None,
        None,
        crate::engine::event_bus::ArtifactWriter::Trigger {
            trigger_id: "report".into(),
        },
    )))
    .await
    .unwrap();
    age_events(&pool).await;
    run_to_rest(&compactor(&pool, &bus, deps(EchoProvider::new()))).await;
    assert_eq!(snapshot(&pool).await, before);
    assert_eq!(
        workspace_log(&pool)
            .await
            .leaves
            .iter()
            .map(|l| l.event_id())
            .collect::<Vec<_>>(),
        leaves_before
    );
    assert!(
        store::caught_up(&pool).await.unwrap(),
        "excluded writes still advance reflection"
    );
    teardown_test_db(&db_name).await;
}

const UNPRICED_MODEL: &str = "my-local-model";

struct MovingDeps {
    priced: PricedDeps,
    model: std::sync::Mutex<String>,
}

impl MovingDeps {
    fn new(provider: &Arc<EchoProvider>, cap_usd: f64) -> Arc<Self> {
        Arc::new(Self {
            priced: PricedDeps {
                provider: provider.clone(),
                model: PRICED_MODEL,
                cap_usd,
                flex: false,
            },
            model: std::sync::Mutex::new(PRICED_MODEL.to_string()),
        })
    }

    fn switch_to(&self, model: &str) {
        *self.model.lock().unwrap() = model.to_string();
    }
}

#[async_trait::async_trait]
impl CompactorDeps for MovingDeps {
    async fn notify_model_down(&self, _model: &str) {}

    async fn model(&self) -> Result<CompactionModel, String> {
        let model = self.model.lock().unwrap().clone();
        Ok(CompactionModel {
            model,
            ..self.priced.model().await?
        })
    }

    fn read_artifact(&self, path: &str, commit: &str) -> Option<String> {
        self.priced.read_artifact(path, commit)
    }

    async fn backfill_estimate(&self) -> Result<StartEstimate, String> {
        self.priced.backfill_estimate().await
    }
}

#[tokio::test]
async fn a_capped_backfill_makes_no_call_on_a_model_without_a_price() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let deps = MovingDeps::new(&provider, 100.0);
    let c = compactor(&pool, &bus, deps.clone());

    c.seed().await.unwrap();
    c.drain_next()
        .await
        .expect("one scope drains on the priced model");
    let before = provider.calls.load(Ordering::SeqCst);
    assert!(before > 0, "the priced model wrote the first scope");
    deps.switch_to(UNPRICED_MODEL);
    c.model_changed().await;
    drain_to_rest(&c).await;

    assert_eq!(provider.calls.load(Ordering::SeqCst), before);
    assert!(!store::is_ready(&pool).await.unwrap());
    teardown_test_db(&db_name).await;
}

async fn paused_on(
    pool: &PgPool,
    bus: &EventBus,
    model: &str,
) -> (Arc<EchoProvider>, Arc<MovingDeps>, Arc<Compactor>) {
    let provider = Arc::new(EchoProvider::new());
    let deps = MovingDeps::new(&provider, 100.0);
    deps.switch_to(model);
    let c = compactor(pool, bus, deps.clone());
    run_to_rest(&c).await;
    let progress = c.backfill_progress().expect("the backfill is paused");
    assert_eq!(progress.unpriced_model.as_deref(), Some(model));
    assert!(!progress.held, "the cap is not reached");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    (provider, deps, c)
}

async fn allow(bus: &EventBus, model: &str) {
    bus.emit(BusEvent::System(
        SystemEvent::TreeBackfillUnpricedModelAllowed {
            model: model.to_string(),
            actor: None,
        },
    ))
    .await
    .unwrap();
}

async fn assert_finished(pool: &PgPool, c: &Arc<Compactor>, fixture: &Fixture) {
    drain_to_rest(c).await;
    assert_every_scope_complete(pool, fixture).await;
    assert!(store::is_ready(pool).await.unwrap());
    assert_eq!(count_events(pool, "TreeBackfillEnded").await, 1);
    assert_eq!(c.backfill_progress(), None);
}

#[tokio::test]
async fn an_unpriced_pause_survives_a_restart_and_is_announced_once() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    paused_on(&pool, &bus, UNPRICED_MODEL).await;
    paused_on(&pool, &bus, UNPRICED_MODEL).await;

    assert_eq!(count_events(&pool, "TreeBackfillModelUnpriced").await, 1);
    let data = newest_data(&pool, "TreeBackfillModelUnpriced").await;
    assert_eq!(data["model"], UNPRICED_MODEL);
    assert_eq!(data["cap_usd"], 100.0);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn parallel_drains_announce_an_unpriced_pause_once() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let deps = MovingDeps::new(&provider, 100.0);
    deps.switch_to(UNPRICED_MODEL);
    let c = compactor(&pool, &bus, deps);
    c.seed().await.unwrap();
    futures::future::join_all((0..4).map(|_| drain_to_rest(&c))).await;

    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(count_events(&pool, "TreeBackfillModelUnpriced").await, 1);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_switch_no_event_announced_pauses_and_ends_on_the_next_re_read() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let (_, deps, c) = paused_on(&pool, &bus, UNPRICED_MODEL).await;

    deps.switch_to(PRICED_MODEL);
    tokio::time::timeout(crate::engine::summary_tree::RETRY * 2, async {
        while c
            .backfill_progress()
            .is_some_and(|p| p.unpriced_model.is_some())
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the timer re-reads the model");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_finished(&pool, &c, &fixture).await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_priced_pick_resumes_the_run_at_once() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let (_, deps, c) = paused_on(&pool, &bus, UNPRICED_MODEL).await;

    deps.switch_to(PRICED_MODEL);
    c.model_changed().await;
    assert_finished(&pool, &c, &fixture).await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_answer_covers_one_model_and_a_second_asks_again() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let (provider, deps, c) = paused_on(&pool, &bus, UNPRICED_MODEL).await;

    allow(&bus, UNPRICED_MODEL).await;
    c.unpriced_model_allowed().await;
    c.drain_next().await.expect("the allowed model runs");
    let allowed_calls = provider.calls.load(Ordering::SeqCst);
    assert!(allowed_calls > 0);

    deps.switch_to("another-local-model");
    c.model_changed().await;
    drain_to_rest(&c).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), allowed_calls);
    let paused = c.backfill_progress().unwrap().unpriced_model;
    assert_eq!(paused.as_deref(), Some("another-local-model"));
    assert_eq!(count_events(&pool, "TreeBackfillModelUnpriced").await, 2);

    deps.switch_to(UNPRICED_MODEL);
    c.model_changed().await;
    assert_finished(&pool, &c, &fixture).await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_pause_moves_to_the_unpriced_model_picked_during_it() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let (provider, deps, c) = paused_on(&pool, &bus, UNPRICED_MODEL).await;

    deps.switch_to("another-local-model");
    c.model_changed().await;
    let paused = c.backfill_progress().unwrap().unpriced_model;
    assert_eq!(paused.as_deref(), Some("another-local-model"));
    allow(&bus, UNPRICED_MODEL).await;
    c.unpriced_model_allowed().await;
    drain_to_rest(&c).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0, "a stale answer");
    assert_eq!(count_events(&pool, "TreeBackfillModelUnpriced").await, 2);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_cap_raise_during_an_unpriced_pause_keeps_the_pause() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let (provider, _, c) = paused_on(&pool, &bus, UNPRICED_MODEL).await;

    c.cap_raised().await;
    let paused = c.backfill_progress().unwrap().unpriced_model;
    assert_eq!(paused.as_deref(), Some(UNPRICED_MODEL));
    drain_to_rest(&c).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn live_work_goes_on_during_an_unpriced_pause() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let (provider, _, c) = paused_on(&pool, &bus, UNPRICED_MODEL).await;

    let fresh = Uuid::new_v4();
    seed(
        &bus,
        fresh,
        EventChannel::Chat,
        vec![json!({"type": "MessageReceived", "mode": "human",
                    "text": format!("a new question {}", "with detail. ".repeat(60))})],
    )
    .await;
    age_events(&pool).await;
    c.mark_dirty(SummaryScope::Thread(fresh), true);
    drain_to_rest(&c).await;
    assert!(provider.calls.load(Ordering::SeqCst) > 0);
    let len = thread_len(&pool, fresh).await;
    assert_complete(&pool, SummaryScope::Thread(fresh), len).await;
    teardown_test_db(&db_name).await;
}

struct SteppingProvider {
    echo: Arc<EchoProvider>,
    deps_model: Arc<MovingDeps>,
    refused: &'static str,
    next: &'static str,
}

#[async_trait::async_trait]
impl LlmProvider for SteppingProvider {
    async fn chat(
        &self,
        messages: Vec<Message>,
        tools: Vec<crate::llm::provider::ToolDefinition>,
        selection: crate::llm::ModelSelection<'_>,
        system_prompt: Option<&str>,
        on_token: Option<crate::llm::provider::TokenCallback>,
        call: crate::llm::metered::CallToken,
    ) -> Result<LlmResponse, Box<dyn std::error::Error + Send + Sync>> {
        assert_eq!(
            selection.pinned_model, selection.model,
            "every call is pinned"
        );
        if selection.model == Some(self.refused) {
            self.deps_model.switch_to(self.next);
            return Err(Box::new(crate::llm::GenerationStepRefused {
                pinned: self.refused.to_string(),
                next: self.next.to_string(),
            }));
        }
        self.echo
            .chat(messages, tools, selection, system_prompt, on_token, call)
            .await
    }

    fn default_model(&self) -> &str {
        self.refused
    }
}

struct SteppingDeps(Arc<MovingDeps>, Arc<SteppingProvider>);

#[async_trait::async_trait]
impl CompactorDeps for SteppingDeps {
    async fn notify_model_down(&self, _model: &str) {}

    async fn model(&self) -> Result<CompactionModel, String> {
        Ok(CompactionModel {
            provider: self.1.clone(),
            ..self.0.model().await?
        })
    }

    fn read_artifact(&self, path: &str, commit: &str) -> Option<String> {
        self.0.read_artifact(path, commit)
    }

    async fn backfill_estimate(&self) -> Result<StartEstimate, String> {
        self.0.backfill_estimate().await
    }
}

fn stepping_to(next: &'static str) -> (Arc<EchoProvider>, Arc<SteppingDeps>) {
    let echo = Arc::new(EchoProvider::new());
    let moving = MovingDeps::new(&echo, 100.0);
    let provider = Arc::new(SteppingProvider {
        echo: echo.clone(),
        deps_model: moving.clone(),
        refused: PRICED_MODEL,
        next,
    });
    (echo, Arc::new(SteppingDeps(moving, provider)))
}

#[tokio::test]
async fn a_step_to_a_version_without_a_price_pauses_the_run() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let (echo, deps) = stepping_to(UNPRICED_MODEL);
    let c = compactor(&pool, &bus, deps);
    run_to_rest(&c).await;

    assert_eq!(echo.calls.load(Ordering::SeqCst), 0);
    let paused = c.backfill_progress().unwrap().unpriced_model;
    assert_eq!(paused.as_deref(), Some(UNPRICED_MODEL));
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_step_to_a_priced_version_completes_with_no_failure_shown() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let mut rx = bus.subscribe();
    let (echo, deps) = stepping_to(FLEX_MODEL);
    let c = compactor(&pool, &bus, deps);
    let outcomes = run_to_rest(&c).await;

    assert!(
        outcomes.iter().all(|(_, d)| *d == Drained::Complete),
        "{outcomes:?}"
    );
    assert_every_scope_complete(&pool, &fixture).await;
    let progress = progress_of(&backfill_frames(&mut rx));
    assert!(progress
        .iter()
        .all(|p| !p.retrying && p.failing_model.is_none()));
    let calls = echo.calls.load(Ordering::SeqCst) as f64;
    let spent = newest_data(&pool, "TreeBackfillEnded").await["spent_usd"]
        .as_f64()
        .unwrap();
    assert!((spent - calls * call_usd_on(FLEX_MODEL, None)).abs() < 1e-9);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_price_only_in_the_file_neither_skips_nor_ends_the_unpriced_pause() {
    use crate::llm::model_prices::price_of;
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let (provider, _, c) = paused_on(&pool, &bus, UNPRICED_MODEL).await;

    let file = PriceFile::pricing(UNPRICED_MODEL, 1.0);
    assert!(price_of(UNPRICED_MODEL).is_some(), "the file prices it");
    assert!(c.follow_price().await, "the pause stays");
    let paused = c.backfill_progress().unwrap().unpriced_model;
    assert_eq!(paused.as_deref(), Some(UNPRICED_MODEL));
    drain_to_rest(&c).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);

    paused_on(&pool, &bus, UNPRICED_MODEL).await;
    drop(file);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_zero_price_in_the_file_moves_neither_the_pause_nor_the_spend() {
    let cap_usd = call_usd_on(PRICED_MODEL, None) * 2.5;
    let mut runs = Vec::new();
    for priced_at_zero in [false, true] {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        seed_workspace(&pool, &bus).await;
        let file = priced_at_zero.then(|| PriceFile::pricing(PRICED_MODEL, 0.0));
        let provider = Arc::new(EchoProvider::new());
        let c = compactor(&pool, &bus, priced(&provider, cap_usd));
        run_to_rest(&c).await;
        let progress = c.backfill_progress().expect("the backfill is held");
        assert!(progress.held, "{progress:?}");
        let calls = provider.calls.load(Ordering::SeqCst);

        c.seed().await.unwrap();
        let again = c.backfill_progress().expect("still held");
        assert!(again.held, "{again:?}");
        let expected = calls as f64 * call_usd_on(PRICED_MODEL, None);
        for spent in [progress.spent_usd, again.spent_usd] {
            assert!((spent.unwrap() - expected).abs() < 1e-9, "{spent:?}");
        }
        runs.push(calls);
        drop(file);
        teardown_test_db(&db_name).await;
    }
    assert_eq!(runs[0], runs[1], "the file moved the pause point");
}

#[tokio::test]
async fn a_price_raised_in_the_file_does_not_raise_the_next_cap() {
    use crate::engine::summary_tree::spend;
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let cap_usd = call_usd_on(PRICED_MODEL, None) / 2.0;
    run_to_rest(&compactor(&pool, &bus, priced(&provider, cap_usd))).await;

    let before = spend::load(&pool).await.unwrap().expect("an open episode");
    let file = PriceFile::pricing(PRICED_MODEL, 1_000.0);
    let after = spend::load(&pool).await.unwrap().expect("an open episode");
    assert_eq!(after.next_cap(), before.next_cap());
    assert_eq!(after, before);
    drop(file);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_cap_pause_outlives_a_lower_recount_until_a_raise() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let fixture = seed_workspace(&pool, &bus).await;
    let provider = Arc::new(EchoProvider::new());
    let deps = priced(&provider, 100.0);
    for event in [
        SystemEvent::TreeBackfillStarted {
            estimate: deps.backfill_estimate().await.unwrap(),
            cap_usd: Some(100.0),
            actor: None,
        },
        SystemEvent::TreeBackfillCapReached {
            spent_usd: 101.0,
            cap_usd: 100.0,
        },
    ] {
        bus.emit(BusEvent::System(event)).await.unwrap();
    }
    let c = compactor(&pool, &bus, deps);
    run_to_rest(&c).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(c.backfill_progress().unwrap().held);
    assert_eq!(count_events(&pool, "TreeBackfillCapReached").await, 1);

    bus.emit(BusEvent::System(SystemEvent::TreeBackfillCapRaised {
        cap_usd: 100.5,
        actor: None,
    }))
    .await
    .unwrap();
    c.cap_raised().await;
    assert_finished(&pool, &c, &fixture).await;
    teardown_test_db(&db_name).await;
}
