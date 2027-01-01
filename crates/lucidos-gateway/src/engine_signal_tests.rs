use super::*;
use lucidos_gateway_base::engine_hop::test_engine;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const QUICK: [Duration; 3] = [Duration::from_millis(20); 3];

fn engine_answering(
    answers: Vec<StatusCode>,
) -> (EngineAddress, Arc<AtomicUsize>, tempfile::TempDir) {
    let dir = test_engine::scratch();
    let seen = Arc::new(AtomicUsize::new(0));
    let counted = seen.clone();
    let app = axum::Router::new().fallback(move || {
        let answer = answers
            .get(counted.fetch_add(1, Ordering::SeqCst))
            .copied()
            .unwrap_or(StatusCode::NO_CONTENT);
        async move { answer }
    });
    (test_engine::serve(&dir, app), seen, dir)
}

#[tokio::test]
async fn a_failed_signal_is_retried_until_the_engine_takes_it() {
    let (engine, seen, _dir) = engine_answering(vec![
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::BAD_GATEWAY,
    ]);
    signal_engine(&engine, "token", "/api/v1/changed", None, "test", &QUICK).await;
    assert_eq!(seen.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_signal_dropped_while_the_engine_restarts_reaches_it_once_it_is_back() {
    let dir = test_engine::scratch();
    let (listener, engine) = test_engine::bind(&dir);
    drop(listener);
    std::fs::remove_file(dir.path().join("run").join("engine")).unwrap();
    let signal = tokio::spawn(async move {
        signal_engine(
            &engine,
            "token",
            "/api/v1/changed",
            None,
            "test",
            &[Duration::from_millis(200); 5],
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let seen = Arc::new(AtomicUsize::new(0));
    let counted = seen.clone();
    test_engine::serve(
        &dir,
        axum::Router::new().fallback(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            async { StatusCode::NO_CONTENT }
        }),
    );
    tokio::time::timeout(Duration::from_secs(5), signal)
        .await
        .expect("the retry finishes")
        .unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_refusal_or_an_older_engine_is_not_retried() {
    for answer in [StatusCode::NOT_FOUND, StatusCode::UNAUTHORIZED] {
        let (engine, seen, _dir) = engine_answering(vec![answer]);
        signal_engine(&engine, "token", "/api/v1/changed", None, "test", &QUICK).await;
        assert_eq!(seen.load(Ordering::SeqCst), 1, "{answer}");
    }
}

#[tokio::test]
async fn a_signal_gives_up_after_its_last_retry() {
    let (engine, seen, _dir) = engine_answering(vec![StatusCode::SERVICE_UNAVAILABLE; 10]);
    signal_engine(&engine, "token", "/api/v1/changed", None, "test", &QUICK).await;
    assert_eq!(seen.load(Ordering::SeqCst), QUICK.len() + 1);
}
