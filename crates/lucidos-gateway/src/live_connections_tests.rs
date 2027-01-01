use super::*;
use futures::{FutureExt as _, StreamExt as _};
use std::time::Duration;

fn device(id: &str) -> Access {
    Access::Device(id.into())
}

fn remote(pairing_id: &str) -> Access {
    Access::Remote {
        name: "cloud".into(),
        pairing_id: pairing_id.into(),
    }
}

fn has_ended(registration: &mut Registration) -> bool {
    registration.ended().now_or_never().is_some()
}

#[test]
fn revoking_a_device_ends_only_its_connections() {
    let connections = Arc::new(LiveConnections::default());
    let mut phone = connections.register(vec![device("phone"), remote("old")], || true);
    let mut laptop = connections.register(vec![device("laptop")], || true);
    assert_eq!(connections.abort_device("phone"), 1);
    assert!(has_ended(&mut phone));
    assert!(!has_ended(&mut laptop));
    assert_eq!(connections.count("laptop"), 1);
}

#[test]
fn retiring_a_remote_pairing_ends_only_its_connections() {
    let connections = Arc::new(LiveConnections::default());
    let mut forgotten = connections.register(vec![device("phone"), remote("old")], || true);
    let mut other = connections.register(vec![device("phone"), remote("new")], || true);
    let mut direct = connections.register(vec![device("phone")], || true);
    assert_eq!(connections.abort_remote("cloud", "old"), 1);
    assert!(has_ended(&mut forgotten));
    assert!(!has_ended(&mut other));
    assert!(!has_ended(&mut direct));
    assert_eq!(connections.abort_device("phone"), 2);
}

#[test]
fn ending_a_pairing_ends_its_own_connections_and_its_relayed_devices() {
    let connections = Arc::new(LiveConnections::default());
    let relayed = crate::relay::namespaced_device_id("p1", "phone");
    let mut stream = connections.register(vec![Access::Pairing("p1".into())], || true);
    let mut socket = connections.register(vec![Access::Device(relayed)], || true);
    let mut other = connections.register(vec![Access::Pairing("p10".into())], || true);
    let mut outgoing = connections.register(vec![remote("p1")], || true);
    assert_eq!(connections.abort_pairing("p1"), 2);
    assert!(has_ended(&mut stream));
    assert!(has_ended(&mut socket));
    assert!(!has_ended(&mut other));
    assert!(!has_ended(&mut outgoing));
}

#[tokio::test]
async fn a_revoke_wakes_a_waiting_connection() {
    let connections = Arc::new(LiveConnections::default());
    let mut registration = connections.register(vec![device("phone")], || true);
    let waiting = tokio::spawn(async move { registration.ended().await });
    tokio::task::yield_now().await;
    connections.abort_device("phone");
    let ended = tokio::time::timeout(Duration::from_secs(1), waiting).await;
    ended.expect("the waiter wakes").unwrap();
}

#[test]
fn a_dropped_connection_leaves_the_map() {
    let connections = Arc::new(LiveConnections::default());
    let registration = connections.register(vec![device("phone")], || true);
    assert_eq!(connections.count("phone"), 1);
    drop(registration);
    assert_eq!(connections.count("phone"), 0);
    assert_eq!(connections.abort_device("phone"), 0);
}

fn endless(source: Arc<()>) -> Response {
    let chunks = futures::stream::repeat_with(move || {
        let _alive = &source;
        Ok::<_, std::io::Error>(Bytes::from_static(b"more"))
    });
    Response::new(Body::from_stream(chunks))
}

#[tokio::test]
async fn a_lost_access_fails_the_body_and_drops_its_source() {
    let connections = Arc::new(LiveConnections::default());
    let source = Arc::new(());
    let response = connections.hold(device("phone"), endless(source.clone()), || true);
    let mut body = response.into_body().into_data_stream();
    assert!(body.next().await.unwrap().is_ok());

    connections.abort_device("phone");
    assert!(body
        .next()
        .await
        .expect("an error, not a clean end")
        .is_err());
    assert_eq!(Arc::strong_count(&source), 1, "the source is dropped");
}

#[tokio::test]
async fn access_lost_before_registration_delivers_nothing() {
    let connections = Arc::new(LiveConnections::default());
    let response = connections.hold(device("phone"), endless(Arc::new(())), || false);
    let mut body = response.into_body().into_data_stream();
    assert!(body.next().await.unwrap().is_err());
}

#[tokio::test]
async fn only_a_short_answer_of_known_size_outlives_its_access() {
    let connections = Arc::new(LiveConnections::default());
    let limit = WHOLE_ANSWER_BYTES as usize;
    for (bytes, survives) in [(0, true), (limit, true), (limit + 1, false)] {
        let response = Response::new(Body::from(vec![0u8; bytes]));
        let held = connections.hold(device("phone"), response, || true);
        assert_eq!(held.body().size_hint().exact(), Some(bytes as u64));
        connections.abort_device("phone");
        let read = axum::body::to_bytes(held.into_body(), usize::MAX).await;
        assert_eq!(read.is_ok(), survives, "{bytes} bytes");
    }
}
