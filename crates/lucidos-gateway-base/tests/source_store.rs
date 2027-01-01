//! Which programs of a source install may run. This file holds one test, because
//! it moves the private folder of its whole process.

use std::path::Path;

use lucidos_gateway_base::build_id::{bypassed_checkout, may_start};
use lucidos_home::source_builds::{checkout_behind, CHECKOUT_FILE, RECORD_FILE, STORES_DIR};

fn put(file: &Path, content: &str) {
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, content).unwrap();
}

#[test]
fn a_checkout_with_a_store_starts_nothing_outside_it() {
    let scratch = tempfile::tempdir().unwrap();
    let top = scratch.path().canonicalize().unwrap();
    std::env::set_var("LUCIDOS_PRIVATE_DIR", top.join("private"));
    let checkout = top.join("lucidos");
    let store = top.join("private").join(STORES_DIR).join("abc");
    let program = ".launch/debug/plain/lucidos-gateway";
    let (outside, inside) = (checkout.join(program), store.join("tree").join(program));
    for root in [&checkout, &store.join("tree")] {
        put(&root.join("scripts/web-dev.sh"), "");
        put(&root.join(program), "");
    }

    assert!(!may_start(&outside, false), "agents can replace it");
    assert!(may_start(&outside, true), "a packaged app has no checkout");
    assert_eq!(bypassed_checkout(&outside).unwrap(), None, "no store yet");

    put(&store.join(CHECKOUT_FILE), checkout.to_str().unwrap());
    put(&store.join(RECORD_FILE), "{}");
    assert!(may_start(&inside, false));
    assert_eq!(bypassed_checkout(&inside).unwrap(), None);
    assert_eq!(bypassed_checkout(&outside).unwrap(), Some(checkout.clone()));

    assert_eq!(checkout_behind(store.join("tree")).unwrap(), checkout);
    assert_eq!(checkout_behind(checkout.clone()).unwrap(), checkout);
}
