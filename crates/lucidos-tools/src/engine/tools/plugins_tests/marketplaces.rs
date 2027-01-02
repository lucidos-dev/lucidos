use super::*;

use crate::core::plugin_marketplaces::load_registry;
use crate::core::ArtifactManager;
use crate::engine::event_bus::{BusEvent, MockEventBus, SystemEvent};
use crate::engine::thread_events::{ActorMode, MessageOrigin, ThreadDirection};

const SOURCE: &str = "https://github.com/example-org/example-repo";

fn workspace() -> (tempfile::TempDir, ArtifactManager) {
    let dir = tempfile::TempDir::new().unwrap();
    let am = ArtifactManager::create_for_test(dir.path().to_path_buf()).unwrap();
    (dir, am)
}

fn agent_actor() -> MessageOrigin {
    MessageOrigin::ThreadLink {
        thread_id: uuid::Uuid::new_v4(),
        title: None,
        spawning_event_id: None,
        mode: ActorMode::Agent,
        direction: ThreadDirection::Parent,
    }
}

fn system_events(bus: &MockEventBus) -> Vec<SystemEvent> {
    bus.emitted_events()
        .into_iter()
        .filter_map(|e| match e {
            BusEvent::System(sys) => Some(sys),
            _ => None,
        })
        .collect()
}

fn registered(bus: &MockEventBus) -> Vec<(String, String, String, Option<MessageOrigin>)> {
    system_events(bus)
        .into_iter()
        .filter_map(|e| match e {
            SystemEvent::PluginMarketplaceRegistered {
                marketplace_id,
                name,
                source,
                actor,
            } => Some((marketplace_id, name, source, actor)),
            _ => None,
        })
        .collect()
}

fn removed_ids(bus: &MockEventBus) -> Vec<String> {
    system_events(bus)
        .into_iter()
        .filter_map(|e| match e {
            SystemEvent::PluginMarketplaceRemoved { marketplace_id, .. } => Some(marketplace_id),
            _ => None,
        })
        .collect()
}

fn data_file_written_paths(bus: &MockEventBus) -> Vec<String> {
    system_events(bus)
        .into_iter()
        .filter_map(|e| match e {
            SystemEvent::DataFileWritten { path, .. } => Some(path),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn registering_announces_the_entity_event_and_the_file_write() {
    let (dir, am) = workspace();
    let bus = MockEventBus::new();

    let out = register_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        dir.path(),
        &am,
        &bus,
        SOURCE,
        Some("Example plugins"),
        None,
    )
    .await
    .expect("register");

    assert!(out.created, "a first registration must report created");
    assert_eq!(out.marketplace.name, "Example plugins");
    assert!(
        !out.saved.commit.is_empty(),
        "the registry commit must be recorded"
    );

    let events = registered(&bus);
    assert_eq!(events.len(), 1, "exactly one PluginMarketplaceRegistered");
    assert_eq!(events[0].0, out.marketplace.id);
    assert_eq!(events[0].1, "Example plugins");
    assert_eq!(events[0].2, SOURCE);

    assert_eq!(
        data_file_written_paths(&bus),
        vec![crate::core::plugin_marketplaces::MARKETPLACES_DATA_PATH.to_string()],
        "the file-level audit event must survive alongside the entity event"
    );
}

#[tokio::test]
async fn renaming_announces_again_with_the_new_name() {
    let (dir, am) = workspace();
    let bus = MockEventBus::new();

    let first = register_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        dir.path(),
        &am,
        &bus,
        SOURCE,
        Some("example repo"),
        None,
    )
    .await
    .expect("register");

    let renamed = register_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        dir.path(),
        &am,
        &bus,
        SOURCE,
        Some("Example's plugins"),
        None,
    )
    .await
    .expect("rename");

    assert!(
        !renamed.created,
        "a re-registration is an upsert, not a create"
    );
    assert_eq!(
        renamed.marketplace.id, first.marketplace.id,
        "the same source must resolve to the same marketplace"
    );
    assert_eq!(
        renamed.marketplaces.len(),
        1,
        "a rename must not add a second marketplace"
    );

    let events = registered(&bus);
    assert_eq!(
        events.len(),
        2,
        "the rename must announce too, not just the create"
    );
    assert_eq!(events[1].1, "Example's plugins", "carrying the NEW name");

    let persisted = load_registry(dir.path()).expect("reload");
    assert_eq!(persisted.marketplaces[0].name, "Example's plugins");
}

#[tokio::test]
async fn removing_announces_the_removal() {
    let (dir, am) = workspace();
    let bus = MockEventBus::new();

    let registration = register_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        dir.path(),
        &am,
        &bus,
        SOURCE,
        None,
        None,
    )
    .await
    .expect("register");

    let removal = unregister_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        dir.path(),
        &am,
        &bus,
        &registration.marketplace.id,
        None,
    )
    .await
    .expect("remove")
    .expect("a registered marketplace must be removable");

    assert!(removal.marketplaces.is_empty());
    assert_eq!(removed_ids(&bus), vec![registration.marketplace.id]);
}

#[tokio::test]
async fn removing_an_unknown_marketplace_is_a_silent_no_op() {
    let (dir, am) = workspace();
    let bus = MockEventBus::new();

    let outcome = unregister_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        dir.path(),
        &am,
        &bus,
        "no-such-id",
        None,
    )
    .await
    .expect("an unknown id is not an error");

    assert!(outcome.is_none(), "an unknown id must report not-found");
    assert!(
        system_events(&bus).is_empty(),
        "a no-op must announce nothing at all"
    );
}

#[tokio::test]
async fn the_actor_reaches_the_announced_event() {
    let (dir, am) = workspace();
    let bus = MockEventBus::new();
    let actor = agent_actor();

    register_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        dir.path(),
        &am,
        &bus,
        SOURCE,
        None,
        Some(actor.clone()),
    )
    .await
    .expect("register");

    let events = registered(&bus);
    assert_eq!(
        events[0].3,
        Some(actor),
        "the acting thread must be stamped on the entity event"
    );
}

#[tokio::test]
async fn an_invalid_source_is_rejected_without_writing_or_announcing() {
    let (dir, am) = workspace();
    let bus = MockEventBus::new();

    let outcome = register_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        dir.path(),
        &am,
        &bus,
        "not a url",
        None,
        None,
    )
    .await;

    assert!(
        matches!(outcome, Err(MarketplaceWriteError::InvalidSource(_))),
        "a bad source must be reported as invalid input, not an engine failure"
    );
    assert!(system_events(&bus).is_empty());
    assert!(load_registry(dir.path())
        .expect("reload")
        .marketplaces
        .is_empty());
}

fn registry_edit() -> String {
    serde_json::json!({
        "marketplaces": [],
        "note": "an edit nobody committed",
    })
    .to_string()
}

#[tokio::test]
async fn a_registry_write_keeps_an_uncommitted_edit_or_changes_nothing() {
    use crate::test_support::git_history;
    for blocked in [false, true] {
        let (dir, am) = workspace();
        let bus = MockEventBus::new();
        let held = crate::engine::git_ops::lock_workspace_repo().await;
        let file = dir.path().join("data").join(MARKETPLACES_DATA_PATH);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, registry_edit()).unwrap();
        if blocked {
            std::fs::write(dir.path().join(".git/index.lock"), "").unwrap();
        }

        let added = register_with_bus(&held, dir.path(), &am, &bus, SOURCE, None, None).await;

        if blocked {
            let refusal = added.err().unwrap().to_string();
            assert!(refusal.contains("Nothing was "), "{refusal}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), registry_edit());
            assert!(bus.emitted_events().is_empty());
            continue;
        }
        let id = added.unwrap().marketplace.id;
        let repo_path = format!("data/{MARKETPLACES_DATA_PATH}");
        assert!(git_history(dir.path(), &repo_path).contains(&registry_edit()));

        let text = std::fs::read_to_string(&file).unwrap();
        let spaced = format!("{text}\n\n");
        std::fs::write(&file, &spaced).unwrap();
        unregister_with_bus(&held, dir.path(), &am, &bus, &id, None)
            .await
            .unwrap();
        assert!(git_history(dir.path(), &repo_path).contains(&spaced));
    }
}
