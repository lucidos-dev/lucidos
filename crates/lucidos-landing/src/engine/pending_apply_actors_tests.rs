use lucidos_core::engine::pending_apply_actors::PendingApplyActors;
use uuid::Uuid;

use crate::engine::thread_events::MessageOrigin;

fn device(id: &str) -> MessageOrigin {
    MessageOrigin::Device {
        device_id: id.into(),
    }
}

#[test]
fn stash_then_take_round_trips_the_actor() {
    let store = PendingApplyActors::default();
    let id = Uuid::new_v4();
    let actor = device("iphone-1");

    store.stash(id, actor.clone());

    assert_eq!(store.take(id), Some(actor));
}

#[test]
fn take_is_one_shot() {
    let store = PendingApplyActors::default();
    let id = Uuid::new_v4();
    store.stash(id, device("d"));

    assert!(store.take(id).is_some());
    assert!(
        store.take(id).is_none(),
        "second take must return None — otherwise a retried cleanup would double-stamp"
    );
}

#[test]
fn take_for_unstashed_change_id_returns_none() {
    let store = PendingApplyActors::default();
    assert!(store.take(Uuid::new_v4()).is_none());
}

#[test]
fn restash_replaces_previous_actor() {
    let store = PendingApplyActors::default();
    let id = Uuid::new_v4();
    store.stash(id, device("phone"));
    store.stash(id, device("laptop"));

    match store.take(id) {
        Some(MessageOrigin::Device { device_id, .. }) => assert_eq!(device_id, "laptop"),
        other => panic!("expected latest stash to win, got {:?}", other),
    }
}

#[test]
fn entries_are_independent_per_change_id() {
    let store = PendingApplyActors::default();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    store.stash(a, device("a-id"));
    store.stash(b, device("b-id"));

    match store.take(a) {
        Some(MessageOrigin::Device { device_id, .. }) => assert_eq!(device_id, "a-id"),
        other => panic!("expected A, got {:?}", other),
    }
    match store.take(b) {
        Some(MessageOrigin::Device { device_id, .. }) => assert_eq!(device_id, "b-id"),
        other => panic!("expected B, got {:?}", other),
    }
}
