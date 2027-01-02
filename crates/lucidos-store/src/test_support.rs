#![cfg(any(test, feature = "test-support"))]

/// INVARIANT: Inbox query tests share the production decoder slot across test databases.
pub static DIAGNOSTIC_QUERY_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

use crate::core::store::MIGRATOR;
use crate::engine::event_bus::{BusEvent, SystemEvent};
use crate::engine::thread_events::{EventMeta, ThreadEvent};
use sqlx::postgres::PgPool;
use std::path::PathBuf;
use uuid::Uuid;

pub(crate) fn migrator() -> &'static sqlx::migrate::Migrator {
    &MIGRATOR
}

pub(crate) fn set_agent_database_url(url: String) {
    crate::core::set_agent_database_url(url);
}

#[path = "test_support_git.rs"]
mod history;

#[path = "test_support_db.rs"]
mod db;
#[path = "test_support_llm.rs"]
mod llm;
#[cfg(test)]
#[allow(unused_imports)]
use db::{
    admin_url, clone_template_db, drop_if_still_stale, drop_stale_templates, template_db_name,
    template_is_ready, STALE_TEMPLATE_SECS,
};
pub use db::{
    install_agent_database_url, offline_pool, seed_change_state, setup_test_db, teardown_test_db,
    test_db_url, MockEventEmitter, AGENT_DATABASE_URL,
};
pub use history::{commit_count, git_history};
pub use llm::{JudgmentChatStub, RecordedRequest, ScriptedProvider};

impl crate::engine::PooledEventEmitter for MockEventEmitter {
    fn pool(&self) -> &PgPool {
        self.pool()
            .expect("MockEventEmitter::with_pool is required when calling pool()")
    }
}

#[async_trait::async_trait]
impl crate::engine::SystemMutationEmitter for MockEventEmitter {
    async fn emit_system_with_boxed_mutation(
        &self,
        event: SystemEvent,
        mutation: crate::engine::SystemMutation,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut tx = crate::engine::PooledEventEmitter::pool(self)
            .begin()
            .await?;
        mutation(&mut tx).await?;
        db::insert_system_event(&mut tx, Uuid::new_v4(), &event, None).await?;
        tx.commit().await?;
        self.record(BusEvent::System(event));
        Ok(())
    }
}

#[derive(Debug)]
struct ServerError {
    code: &'static str,
    message: String,
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ServerError {}

impl sqlx::error::DatabaseError for ServerError {
    fn message(&self) -> &str {
        &self.message
    }
    fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
        Some(self.code.into())
    }
    fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
        self
    }
    fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
        self
    }
    fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        self
    }
    fn kind(&self) -> sqlx::error::ErrorKind {
        sqlx::error::ErrorKind::Other
    }
}

pub fn server_error(code: &'static str, message: &str) -> sqlx::Error {
    sqlx::Error::Database(Box::new(ServerError {
        code,
        message: message.to_string(),
    }))
}

pub async fn aux_captures(pool: &PgPool, thread_id: Uuid, purpose: &str) -> Vec<serde_json::Value> {
    sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT payload FROM events \
         WHERE thread_id = $1 AND event_type = 'ContextCaptured' \
           AND payload->>'purpose' = $2 \
         ORDER BY sequence ASC",
    )
    .bind(thread_id)
    .bind(purpose)
    .fetch_all(pool)
    .await
    .expect("read auxiliary captures")
}

pub async fn seed_thread_event(
    bus: &(impl crate::engine::event_bus::EventBusEmitter + ?Sized),
    thread_id: Uuid,
    event: ThreadEvent,
) -> Uuid {
    let event_type = event.event_type();
    bus.emit(crate::engine::event_bus::BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta::NONE,
    })
    .await
    .unwrap_or_else(|e| panic!("seed {event_type} on thread {thread_id}: {e}"))
    .unwrap_or_else(|| {
        panic!("seed {event_type} on thread {thread_id} was not persisted (emit returned None)")
    })
    .event_id
}

pub async fn seed_pre_gate_card(pool: &PgPool, thread_id: Uuid, event: ThreadEvent) {
    seed_open_card(
        pool,
        thread_id,
        event.event_type(),
        event.to_payload(&EventMeta::NONE),
    )
    .await;
}

pub async fn seed_open_card(
    pool: &PgPool,
    thread_id: Uuid,
    event_type: &str,
    payload: serde_json::Value,
) {
    let result = sqlx::query(include_str!("../tests/fixtures/seed_open_card.sql"))
        .bind(thread_id)
        .bind(event_type)
        .bind(payload)
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("seed open {event_type} on thread {thread_id}: {e}"));
    assert_eq!(result.rows_affected(), 1, "missing summary for {thread_id}");
}

pub async fn wait_until_blocked_on_locks(pool: &PgPool, n: i64) {
    for _ in 0..200 {
        let blocked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if blocked >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("fewer than {n} backends ever blocked on a lock, so the race never happened");
}

pub async fn refuse_event_type(pool: &PgPool, event_type: &str) {
    sqlx::query(&format!(
        "CREATE FUNCTION refuse_event() RETURNS trigger AS $$ BEGIN \
         IF NEW.event_type = '{event_type}' THEN RAISE EXCEPTION 'refused'; END IF; \
         RETURN NEW; END $$ LANGUAGE plpgsql"
    ))
    .execute(pool)
    .await
    .expect("create the refusing function");
    sqlx::query(
        "CREATE TRIGGER refuse_event BEFORE INSERT ON events \
         FOR EACH ROW EXECUTE FUNCTION refuse_event()",
    )
    .execute(pool)
    .await
    .expect("create the refusing trigger");
}

pub fn message_received(text: &str) -> ThreadEvent {
    ThreadEvent::MessageReceived {
        provider: None,
        reaction_event_id: None,
        voice_session_id: None,
        wake_mode: None,
        text: text.into(),
        user_image_hashes: vec![],
        device_id: None,
        image_description: None,
        parent_thread_id: None,
        spawning_event_id: None,
        mode: crate::engine::thread_events::ActorMode::Human,
        model: None,
        reasoning_effort: None,
        origin: None,
    }
}

pub fn every_side_question_event() -> Vec<ThreadEvent> {
    let side_question_id = Uuid::new_v4();
    vec![
        ThreadEvent::SideQuestionAsked {
            side_question_id,
            question: "what does this return?".into(),
            image_hashes: vec![],
        },
        ThreadEvent::SideQuestionAnswered {
            side_question_id,
            answer: "A string.".into(),
        },
        ThreadEvent::SideQuestionFailed {
            side_question_id,
            error: "no answer".into(),
        },
        ThreadEvent::SideQuestionDismissed { side_question_id },
    ]
}

pub async fn make_repo_and_worktree(branch: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();

    use crate::core::git::git_cmd;
    git_cmd(&["init", "-b", "main"], &repo).await.unwrap();
    git_cmd(&["config", "user.email", "test@example.com"], &repo)
        .await
        .unwrap();
    git_cmd(&["config", "user.name", "Test"], &repo)
        .await
        .unwrap();
    std::fs::write(repo.join("seed.txt"), "x").unwrap();
    git_cmd(&["add", "."], &repo).await.unwrap();
    git_cmd(&["commit", "-m", "init"], &repo).await.unwrap();

    let wt = tmp.path().join("wt");
    git_cmd(
        &["worktree", "add", wt.to_str().unwrap(), "-b", branch],
        &repo,
    )
    .await
    .unwrap();

    (tmp, repo, wt)
}

pub async fn read_change_state(
    pool: &PgPool,
    thread_id: Uuid,
) -> crate::engine::thread_lifecycle::CodingAgentChangeState {
    let (kind, reason, requires_restart) = sqlx::query_as::<_, (String, Option<String>, bool)>(
        "SELECT coding_agent_change_state, coding_agent_unproposed_reason, \
                coding_agent_requires_restart \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_one(pool)
    .await
    .unwrap();
    crate::engine::thread_lifecycle::CodingAgentChangeState::from_columns(
        &kind,
        reason.as_deref(),
        requires_restart,
    )
}

pub async fn read_change_state_kind(
    pool: &PgPool,
    thread_id: Uuid,
) -> crate::engine::thread_lifecycle::ChangeStateKind {
    read_change_state(pool, thread_id).await.kind()
}

pub async fn in_engine_child(test: &str) -> bool {
    const CHILD: &str = "LUCIDOS_TEST_ENGINE_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(test) {
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture", "--include-ignored"])
            .env(
                "RUST_MIN_STACK",
                crate::engine_runtime::WORKER_THREAD_STACK_SIZE.to_string(),
            )
            .env(CHILD, test)
            .env("HOME", home.path())
            .env("LUCIDOS_CLI_BIN", home.path().join(".local/bin/lucidos"))
            .env_remove("LUCIDOS_GATEWAY_DATA")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "the child must execute exactly one test: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    false
}

pub fn run_on_engine_runtime<M, F>(name: &'static str, make_test: M)
where
    M: FnOnce() -> F + Send + 'static,
    F: std::future::Future<Output = ()>,
{
    let test = std::thread::Builder::new()
        .stack_size(crate::engine_runtime::WORKER_THREAD_STACK_SIZE)
        .spawn(move || {
            crate::engine_runtime::build_runtime()
                .expect("the engine runtime builds")
                .block_on(async move {
                    if in_engine_child(name).await {
                        make_test().await;
                    }
                })
        })
        .expect("the test thread starts");
    if let Err(panic) = test.join() {
        std::panic::resume_unwind(panic);
    }
}

pub fn event_wait_started(wait_id: Uuid) -> ThreadEvent {
    ThreadEvent::EventWaitStarted {
        background_timing: None,
        wait_id,
        tool_use_id: format!("toolu_{}", wait_id.simple()),
        on: vec![crate::core::event_subscription::EventSubscription {
            event_type: "BackgroundBashCompleted".into(),
            condition: None,
        }],
        reason: "the e2e suite to finish".into(),
        armed_at: chrono::Utc::now(),
        expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
        watermark: 0,
    }
}

pub async fn seed_credential(
    pool: &PgPool,
    service_name: &str,
    base_url: &str,
    auth_type: crate::core::AuthType,
    auth_value: &str,
) {
    let bus = MockEventEmitter::with_pool(pool.clone());
    crate::core::CredentialStore::upsert(
        pool,
        &bus,
        service_name,
        &[base_url.to_string()],
        auth_type,
        auth_value,
        None,
        None,
        None,
    )
    .await
    .unwrap_or_else(|e| panic!("seed credential {service_name}: {e}"));
}

pub async fn delete_credential(pool: &PgPool, service_name: &str) {
    let bus = MockEventEmitter::with_pool(pool.clone());
    let Some(id) = sqlx::query_scalar::<_, uuid::Uuid>(
        "SELECT id FROM credentials WHERE service_name = $1 LIMIT 1",
    )
    .bind(service_name)
    .fetch_optional(pool)
    .await
    .unwrap_or_else(|e| panic!("look up credential {service_name}: {e}")) else {
        return;
    };
    crate::core::CredentialStore::delete(pool, &bus, id, None)
        .await
        .unwrap_or_else(|e| panic!("delete credential {service_name}: {e}"));
}

pub async fn seed_device(pool: &PgPool, id: &str, user_agent: Option<&str>, name: Option<&str>) {
    let bus = MockEventEmitter::with_pool(pool.clone());
    crate::core::DeviceStore::register(pool, &bus, id, user_agent, None)
        .await
        .unwrap_or_else(|e| panic!("seed device {id}: {e}"));
    if name.is_some() {
        crate::core::DeviceStore::rename(pool, &bus, id, name, None, None)
            .await
            .unwrap_or_else(|e| panic!("name device {id}: {e}"));
    }
}

pub async fn seed_preference(pool: &PgPool, key: &str, value: &str) -> Result<(), sqlx::Error> {
    let bus = MockEventEmitter::with_pool(pool.clone());
    crate::core::PreferenceStore::set(pool, &bus, key, value, None).await
}

pub async fn seed_preference_for_device(
    pool: &PgPool,
    key: &str,
    value: &str,
    device_id: &str,
) -> Result<(), sqlx::Error> {
    let bus = MockEventEmitter::with_pool(pool.clone());
    crate::core::PreferenceStore::set_for_device(pool, &bus, key, value, device_id, None).await
}

pub async fn seed_trigger_event(
    pool: &PgPool,
    trigger_id: &str,
    event_type: &str,
    created: &str,
    payload: serde_json::Value,
) {
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, aggregate, aggregate_id, created) \
         VALUES ($1, $2, $3, 'trigger', $4, $5::timestamptz)",
    )
    .bind(Uuid::new_v4())
    .bind(event_type)
    .bind(payload)
    .bind(trigger_id)
    .bind(created)
    .execute(pool)
    .await
    .expect("insert trigger event");
}

pub mod source_scan {
    use std::path::{Path, PathBuf};

    pub fn src_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
    }

    fn source_roots() -> Vec<PathBuf> {
        // Order higher-tier implementation crates before `lucidos-events` (pure DTOs)
        // so `engine_source(rel)` resolves split modules like `core/shell.rs` or
        // `core/mcp_servers.rs` to their implementation rather than their DTO stub.
        const SIBLINGS: &[&str] = &[
            "lucidos-core",
            "lucidos-content",
            "lucidos-snapshot",
            "lucidos-llm",
            "lucidos-agent-runtime",
            "lucidos-engine",
            "lucidos-api",
            "lucidos-api-diagnostics",
            "lucidos-api-proxy",
            "lucidos-api-threads",
            "lucidos-tools",
            "lucidos-chat",
            "lucidos-agent-session",
            "lucidos-agent-loop",
            "lucidos-llm-providers",
            "lucidos-runtime",
            "lucidos-agent-claude-code",
            "lucidos-agent-codex",
            "lucidos-agent-copilot",
            "lucidos-agent-pi",
            "lucidos-event-hooks",
            "lucidos-voice",
            "lucidos-memory",
            "lucidos-scheduler",
            "lucidos-git",
            "lucidos-guard",
            "lucidos-mcp",
            "lucidos-landing",
            "lucidos-event-wait",
            "lucidos-events",
        ];
        let root = src_root();
        let mut out = Vec::with_capacity(SIBLINGS.len() + 1);
        out.push(root.clone());
        out.extend(SIBLINGS.iter().map(|c| root.join(format!("../../{c}/src"))));
        out
    }

    pub fn engine_sources(rel: &str) -> Vec<PathBuf> {
        source_roots()
            .into_iter()
            .map(|root| root.join(rel))
            .filter(|path| path.exists())
            .collect()
    }

    pub fn engine_source(rel: &str) -> PathBuf {
        engine_sources(rel)
            .into_iter()
            .next()
            .unwrap_or_else(|| src_root().join(rel))
    }

    pub fn is_test_path(rel: &str) -> bool {
        rel.split('/').any(|part| {
            let base = part.strip_suffix(".rs").unwrap_or(part);
            base == "tests" || base == "bin" || base.ends_with("_test") || base.ends_with("_tests")
        })
    }

    pub fn read_production_source(path: &Path) -> String {
        let text = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        if text.lines().any(|line| {
            matches!(
                line.trim(),
                "#![cfg(test)]" | r#"#![cfg(any(test, feature = "test-support"))]"#
            )
        }) {
            return String::new();
        }
        match text.find("\n#[cfg(test)]") {
            Some(idx) => text[..idx].to_string(),
            None => text,
        }
    }

    /// Every production function of the engine's crates, as `crate/path::name`
    /// and its text. Test modules, test-only items and binaries are left out.
    pub fn production_functions() -> Vec<(String, String)> {
        let crates = src_root().join("../..");
        let boot = ["lucidos-engine-boot", "lucidos-engine-bin"].map(|c| crates.join(c));
        let mut out = Vec::new();
        for root in source_roots()
            .into_iter()
            .chain(boot.map(|c| c.join("src")))
        {
            let root = root.canonicalize().expect("a source root");
            let owner = root.parent().and_then(Path::file_name).expect("a crate");
            let mut stack = vec![root.clone()];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir).expect("read_dir").flatten() {
                    let path = entry.path();
                    let rel = path.strip_prefix(&root).expect("under src");
                    let rel = rel.to_string_lossy().into_owned();
                    if is_test_path(&rel) || rel.contains("test_support") {
                        continue;
                    }
                    if path.is_dir() {
                        stack.push(path);
                    } else if rel.ends_with(".rs") && !read_production_source(&path).is_empty() {
                        let text = std::fs::read_to_string(&path).expect("read a source");
                        let file = format!("{}/{rel}", owner.to_string_lossy());
                        for (name, body) in functions(&text) {
                            out.push((format!("{file}::{name}"), body));
                        }
                    }
                }
            }
        }
        out.sort();
        out
    }

    /// Raw strings in a test module can hold a brace at the margin, so its end
    /// is the next production item.
    fn after_test_module(lines: &[&str], start: usize) -> usize {
        const ITEMS: [&str; 10] = [
            "pub ",
            "pub(",
            "fn ",
            "async fn ",
            "impl",
            "struct ",
            "enum ",
            "const ",
            "static ",
            "#[",
        ];
        (start + 1..lines.len())
            .find(|n| lines[n - 1].is_empty() && ITEMS.iter().any(|i| lines[*n].starts_with(i)))
            .unwrap_or(lines.len())
    }

    fn functions(text: &str) -> Vec<(String, String)> {
        let lines: Vec<&str> = text.lines().collect();
        let indent = |line: &str| line.len() - line.trim_start().len();
        let end_of = |start: usize| {
            let depth = indent(lines[start]);
            if lines[start].trim_end().ends_with('}') {
                return start + 1;
            }
            // A brace at the margin inside a raw string has text right below it.
            let closes = |n: usize| {
                let line = lines[n].trim();
                indent(lines[n]) == depth
                    && (line.ends_with(';')
                        || line == "}"
                            && (depth > 0 || lines.get(n + 1).is_none_or(|l| l.is_empty())))
            };
            (start..lines.len())
                .find(|n| closes(*n))
                .map_or(lines.len(), |n| n + 1)
        };
        let mut out = Vec::new();
        let mut at = 0;
        while at < lines.len() {
            let line = lines[at].trim_start();
            if line.starts_with("#[cfg(test)]") || line.starts_with("#[cfg(any(test") {
                let item = lines[at..].iter().position(|l| !l.trim().starts_with("#["));
                let item = at + item.unwrap_or(0);
                at = match lines[item].starts_with("mod ") && lines[item].ends_with('{') {
                    true => after_test_module(&lines, item),
                    false => end_of(item),
                };
                continue;
            }
            let words: Vec<&str> = line.split([' ', '(', '<']).collect();
            let named = words.iter().position(|w| *w == "fn").filter(|n| *n < 5);
            if let (Some(n), false) = (named, line.starts_with("//")) {
                let end = end_of(at);
                if at > 0 && lines[at - 1].trim_end().ends_with("test]") {
                    at = end;
                    continue;
                }
                let body = lines[at..end].iter();
                let body = body.filter(|l| !l.trim_start().starts_with("//"));
                out.push((
                    words.get(n + 1).unwrap_or(&"").to_string(),
                    body.copied().collect::<Vec<_>>().join("\n"),
                ));
                at = end;
                continue;
            }
            at += 1;
        }
        out
    }

    pub fn production_sources() -> Vec<(String, String)> {
        let mut out = Vec::new();
        let boot = "../../lucidos-engine-boot/src";
        let roots = source_roots()
            .into_iter()
            .map(|root| ("", root))
            .chain([(boot, src_root().join(boot))]);
        for (prefix, source_root) in roots {
            let mut stack = vec![source_root.clone()];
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
                        .strip_prefix(&source_root)
                        .expect("under src")
                        .to_string_lossy()
                        .replace('\\', "/");
                    if is_test_path(&rel) {
                        continue;
                    }
                    let text = read_production_source(&path);
                    if !text.is_empty() {
                        let rel = if prefix.is_empty() {
                            rel
                        } else {
                            format!("{prefix}/{rel}")
                        };
                        out.push((rel, text));
                    }
                }
            }
        }
        let executable = "../../lucidos-engine-bin/src/main.rs";
        out.push((
            executable.to_owned(),
            read_production_source(&src_root().join(executable)),
        ));
        out.sort();
        out
    }
}

pub fn self_signed_pem() -> (Vec<u8>, Vec<u8>) {
    use openssl::asn1::Asn1Time;
    use openssl::hash::MessageDigest;
    use openssl::pkey::PKey;
    use openssl::rsa::Rsa;
    use openssl::x509::extension::SubjectAlternativeName;
    use openssl::x509::{X509NameBuilder, X509};

    let key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
    let mut subject = X509NameBuilder::new().unwrap();
    subject.append_entry_by_text("CN", "localhost").unwrap();
    let subject = subject.build();

    let mut builder = X509::builder().unwrap();
    builder.set_version(2).unwrap();
    builder.set_subject_name(&subject).unwrap();
    builder.set_issuer_name(&subject).unwrap();
    builder.set_pubkey(&key).unwrap();
    builder
        .set_not_before(&Asn1Time::days_from_now(0).unwrap())
        .unwrap();
    builder
        .set_not_after(&Asn1Time::days_from_now(1).unwrap())
        .unwrap();
    let san = SubjectAlternativeName::new()
        .ip("127.0.0.1")
        .dns("localhost")
        .build(&builder.x509v3_context(None, None))
        .unwrap();
    builder.append_extension(san).unwrap();
    builder.sign(&key, MessageDigest::sha256()).unwrap();

    (
        builder.build().to_pem().unwrap(),
        key.private_key_to_pem_pkcs8().unwrap(),
    )
}

#[cfg(test)]
#[path = "test_support_tests.rs"]
mod tests;
