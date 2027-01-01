use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::*;
use crate::test_support::{setup_test_db, teardown_test_db, MockEventEmitter};
use lucidos_store::core::environment_variables::VariableAuthor;
use lucidos_store::engine::event_bus::BusEvent;
use lucidos_store::engine::thread_events::{agent_tool_actor, device_actor, MessageOrigin};

fn agent() -> Option<MessageOrigin> {
    Some(agent_tool_actor(Uuid::new_v4()))
}

async fn save(bus: &MockEventEmitter, name: &str, actor: Option<MessageOrigin>) {
    EnvironmentVariableStore::upsert(bus, name, "the-value", actor)
        .await
        .expect("save");
}

fn notices(bus: &MockEventEmitter) -> Vec<(String, String)> {
    bus.emitted()
        .into_iter()
        .filter_map(|event| match event {
            BusEvent::System(SystemEvent::NotificationCreated { title, message, .. }) => {
                Some((title, message))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn every_value_that_stopped_loading_gets_one_notice_and_nothing_else_does() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    for name in ENGINE_READ_NAMES {
        save(&bus, name, None).await;
    }
    save(&bus, "GIT_SSH_COMMAND", agent()).await;
    let expected = ENGINE_READ_NAMES.len() + 1;
    for (name, author) in [
        ("LUCIDOS_STATIC_DIR", agent()),
        ("MY_FLAG", agent()),
        ("LUCIDOS_REPO", agent()),
        ("BASH_ENV", Some(device_actor("owner-phone"))),
        ("PAGER", None),
    ] {
        save(&bus, name, author).await;
    }

    announce_unloaded_variables(&pool, &bus).await;

    let sent = notices(&bus);
    assert_eq!(sent.len(), expected, "{sent:?}");
    for name in ENGINE_READ_NAMES {
        assert!(
            sent.iter().any(
                |(title, message)| title == "Lucidos no longer uses a saved variable"
                    && message.contains(&format!("`{name}`"))
            ),
            "{name}"
        );
    }
    assert!(sent.iter().any(
        |(title, message)| title == "A variable an agent set is on hold"
            && message.contains("`GIT_SSH_COMMAND`")
    ));
    assert!(sent.iter().all(|(_, text)| !text.contains("the-value")));

    announce_unloaded_variables(&pool, &bus).await;
    assert_eq!(notices(&bus).len(), expected, "a restart repeats nothing");

    save(&bus, "GIT_SSH_COMMAND", agent()).await;
    announce_unloaded_variables(&pool, &bus).await;
    assert_eq!(notices(&bus).len(), expected + 1, "a new value is new");

    save(&bus, "GIT_SSH_COMMAND", Some(device_actor("owner-phone"))).await;
    announce_unloaded_variables(&pool, &bus).await;
    assert_eq!(notices(&bus).len(), expected + 1, "the owner settled it");
    teardown_test_db(&db).await;
}

/// Names an engine crate reads that no stored variable is meant to supply.
const NOT_A_USERS_SETTING: &[(&str, &str)] = &[
    ("CLAUDE_CONFIG_DIR", "read from the agent's own set first"),
    (
        "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
        "read from the agent's own set first",
    ),
    ("DATABASE_URL", "read before any saved variable loads"),
    (
        "TOKIO_WORKER_THREADS",
        "read before any saved variable loads",
    ),
    (
        "SCREENDIR",
        "only the owner's own login names their servers",
    ),
    ("VITE_PORT", "set by the source launcher"),
    (
        "LUCIDOS_E2E_ISOLATE_ORIGIN",
        "set by the e2e harness to isolate test engines from origin",
    ),
];

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .to_path_buf()
}

/// The engine binary's own crates, followed from its manifest.
fn engine_crates() -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut next = vec!["lucidos-engine-bin".to_string()];
    while let Some(name) = next.pop() {
        let manifest = crates_dir().join(&name).join("Cargo.toml");
        let Ok(manifest) = std::fs::read_to_string(manifest) else {
            continue;
        };
        if !found.insert(name) {
            continue;
        }
        let mut runtime = false;
        for line in manifest.lines() {
            if line.starts_with('[') {
                runtime = line.contains("dependencies]") && !line.contains("dev-");
            } else if runtime && line.starts_with("lucidos-") {
                let end = line.find([' ', '.', '=']).unwrap_or(line.len());
                next.push(line[..end].to_string());
            }
        }
    }
    found
}

fn shipped_sources(dir: &Path, into: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("read a source folder") {
        let path = entry.expect("entry").path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if path.is_dir() {
            if name != "bin" && !name.contains("test") {
                shipped_sources(&path, into);
            }
        } else if name.ends_with(".rs") && !name.contains("test") {
            let source = std::fs::read_to_string(&path).expect("read a source file");
            let shipped = source.split("#[cfg(test)]\nmod ").next().unwrap_or("");
            into.push(shipped.to_string());
        }
    }
}

#[test]
fn no_name_the_engine_reads_stops_loading_without_a_notice() {
    let mut sources = Vec::new();
    for name in engine_crates() {
        let src = crates_dir().join(name).join("src");
        if src.is_dir() {
            shipped_sources(&src, &mut sources);
        }
    }
    let constant =
        regex::Regex::new(r#"const ([A-Z0-9_]+): &(?:'static )?str\s*=\s*"([A-Z0-9_]+)""#).unwrap();
    let mut constants: BTreeMap<&str, &str> = BTreeMap::new();
    for source in &sources {
        for found in constant.captures_iter(source) {
            let (_, [name, value]) = found.extract();
            constants.insert(name, value);
        }
    }
    let alias = regex::Regex::new(r"use (?:[a-z_]+::)+([A-Z0-9_]+) as ([A-Z0-9_]+);").unwrap();
    for source in &sources {
        for found in alias.captures_iter(source) {
            let (_, [original, renamed]) = found.extract();
            if let Some(value) = constants.get(original).copied() {
                constants.insert(renamed, value);
            }
        }
    }
    let read = regex::Regex::new(
        r#"(?:env::var|env::var_os|inherited_env_var)\(\s*(?:"([A-Z0-9_]+)"|(?:[a-z_]+::)*([A-Z0-9_]+))\s*,?\s*\)"#,
    )
    .unwrap();
    let mut names: BTreeSet<&str> = BTreeSet::new();
    for source in &sources {
        for found in read.captures_iter(source) {
            if let Some(literal) = found.get(1) {
                names.insert(literal.as_str());
            } else if let Some(name) = found.get(2) {
                names.insert(
                    constants
                        .get(name.as_str())
                        .copied()
                        .unwrap_or(name.as_str()),
                );
            }
        }
    }
    assert!(names.contains("HF_ENDPOINT") && names.contains("OPENAI_API_KEY"));

    let unlisted: Vec<&str> = names
        .into_iter()
        .filter(|name| Reach::of(name, VariableAuthor::Agent) == Reach::AgentCommands)
        .filter(|name| !ENGINE_READ_NAMES.contains(name))
        .filter(|name| NOT_A_USERS_SETTING.iter().all(|(known, _)| known != name))
        .collect();
    assert!(
        unlisted.is_empty(),
        "The engine reads these, and a saved one would stop loading silently: {unlisted:?}. \
         Add each to ENGINE_READ_NAMES, or to NOT_A_USERS_SETTING with the reason."
    );
}
