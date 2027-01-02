use super::super::store_frontend::tests::Fixture;
use super::*;

const DEP: &str = "node_modules/dep/index.js";

fn install(f: &Fixture, stamp: &str) {
    let tree = f.frontend.store().frontend_tree();
    std::fs::create_dir_all(tree.join("node_modules/dep")).unwrap();
    std::fs::write(tree.join("node_modules/.package-lock.json"), "{}").unwrap();
    std::fs::write(tree.join(DEP), stamp).unwrap();
    std::fs::write(tree.join(DEPS_STAMP), format!("{stamp}\n")).unwrap();
}

/// Whether a refresh was due, after running it.
async fn refresh(state: &mut CheckoutRefresh, f: &Fixture, sandbox: Option<&Sandbox>) -> bool {
    let Some(due) = state.due(&f.frontend, &f.checkout).await else {
        return false;
    };
    state.run(due, sandbox).await;
    true
}

#[tokio::test]
async fn the_checkout_follows_each_published_frontend_once() {
    let f = Fixture::new().await;
    let bare = Some(&Sandbox::unsandboxed());
    let mut state = CheckoutRefresh::default();
    install(&f, "deps 1");
    assert!(!refresh(&mut state, &f, bare).await, "not published yet");

    f.publish(&f.client_2, 0);
    assert!(refresh(&mut state, &f, bare).await);
    let copied = || std::fs::read_to_string(f.checkout.join(DEP)).unwrap();
    assert_eq!(copied(), "deps 1");
    assert!(!refresh(&mut state, &f, bare).await, "up to date");

    std::fs::write(f.checkout.join(DEP), "an agent's edit").unwrap();
    f.aim_at(&f.client_1);
    f.publish(&f.client_1, 0);
    assert!(refresh(&mut state, &f, bare).await, "a new commit");
    assert_eq!(copied(), "an agent's edit", "the same install stays");

    install(&f, "deps 2");
    assert!(refresh(&mut state, &f, bare).await);
    assert_eq!(copied(), "deps 2");

    std::fs::remove_dir_all(f.checkout.join("node_modules")).unwrap();
    assert!(refresh(&mut state, &f, bare).await, "a removed install");
    assert_eq!(copied(), "deps 2");
}

#[tokio::test]
async fn a_failed_refresh_waits_for_something_new() {
    let f = Fixture::new().await;
    f.publish(&f.client_2, 0);
    let mut state = CheckoutRefresh::default();
    assert!(refresh(&mut state, &f, None).await, "it needs a sandbox");
    assert!(!refresh(&mut state, &f, None).await);
    let bare = Some(&Sandbox::unsandboxed());
    assert!(refresh(&mut CheckoutRefresh::default(), &f, bare).await);
}

#[tokio::test]
async fn a_running_build_or_refresh_goes_first() {
    let f = Fixture::new().await;
    f.publish(&f.client_2, 0);
    let state = CheckoutRefresh::default();
    for lock in [
        f.frontend.store().frontend_lock_path(),
        f.frontend.store().root().join(REFRESH_LOCK),
    ] {
        let held = OwnerLock::acquire(&lock).unwrap();
        assert!(state.due(&f.frontend, &f.checkout).await.is_none());
        drop(held);
    }
    assert!(state.due(&f.frontend, &f.checkout).await.is_some());
}
