use super::*;

const MEMBER: &str = "crates/lucidos-app/node_modules";

struct Trees {
    _tmp: tempfile::TempDir,
    store: PathBuf,
    staging: PathBuf,
    checkout: PathBuf,
}

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn trees() -> Trees {
    let tmp = tempfile::tempdir().unwrap();
    let top = tmp.path().canonicalize().unwrap();
    let t = Trees {
        store: top.join("store/frontend"),
        staging: top.join("store/staging"),
        checkout: top.join("checkout"),
        _tmp: tmp,
    };
    write(t.store.join("node_modules/.package-lock.json"), "{}");
    write(t.store.join("node_modules/dep/index.js"), "new");
    write(t.store.join(MEMBER).join("nested/index.js"), "new");
    write(t.checkout.join("node_modules/gone/index.js"), "old");
    write(t.checkout.join("crates/lucidos-app/package.json"), "{}");
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&t.checkout)
        .status()
        .unwrap();
    assert!(init.success());
    t
}

impl Trees {
    async fn copy(&self) -> Result<(), String> {
        copy_node_modules(&self.store, &self.checkout, &self.staging, None).await
    }

    fn assert_own_copy(&self, rel: &str) {
        let inode = |root: &Path| std::fs::metadata(root.join(rel)).unwrap().ino();
        assert_ne!(inode(&self.store), inode(&self.checkout), "{rel} is linked");
        assert_eq!(
            std::fs::read_to_string(self.checkout.join(rel)).unwrap(),
            "new"
        );
    }

    fn assert_nothing_staged(&self) {
        assert_eq!(std::fs::read_dir(&self.staging).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn the_checkout_gets_its_own_copy_of_each_install() {
    let t = trees();
    t.copy().await.unwrap();
    t.assert_own_copy("node_modules/dep/index.js");
    t.assert_own_copy("crates/lucidos-app/node_modules/nested/index.js");
    assert!(!t.checkout.join("node_modules/gone").exists());
    t.assert_nothing_staged();
}

#[tokio::test]
async fn a_member_install_that_the_store_lacks_is_removed() {
    let t = trees();
    std::fs::remove_dir_all(t.store.join(MEMBER)).unwrap();
    write(t.checkout.join(MEMBER).join("stale/index.js"), "old");
    t.copy().await.unwrap();
    assert!(!t.checkout.join(MEMBER).exists());
}

#[tokio::test]
async fn an_unfinished_install_replaces_nothing() {
    let t = trees();
    std::fs::remove_file(t.store.join("node_modules/.package-lock.json")).unwrap();
    assert!(t.copy().await.is_err());
    assert!(t.checkout.join("node_modules/gone/index.js").is_file());
}

#[tokio::test]
async fn a_planted_link_is_replaced_and_never_followed() {
    let t = trees();
    let outside = t.checkout.with_file_name("outside");
    write(outside.join("keep"), "original");
    std::fs::remove_dir_all(t.checkout.join("node_modules")).unwrap();
    std::os::unix::fs::symlink(&outside, t.checkout.join("node_modules")).unwrap();
    t.copy().await.unwrap();
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    t.assert_own_copy("node_modules/dep/index.js");
}

#[tokio::test]
async fn a_checkout_on_another_disk_gets_the_same_tree_through_an_archive() {
    let t = trees();
    let sandbox = Sandbox::unsandboxed();
    for rel in ["node_modules", MEMBER] {
        let (folder, args) = (t.store.join(rel), [OsStr::new(rel)]);
        unpack(
            &sandbox,
            &t.checkout,
            &t.staging,
            &folder,
            UNPACK_FOLDER,
            &args,
        )
        .await
        .unwrap();
    }
    t.assert_own_copy("node_modules/dep/index.js");
    t.assert_own_copy("crates/lucidos-app/node_modules/nested/index.js");
    assert!(!t.checkout.join("node_modules/gone").exists());
    assert!(!t.checkout.join(".git/lucidos-unpack").exists());
    t.assert_nothing_staged();
}

#[tokio::test]
async fn the_newest_rendering_of_each_step_reaches_the_checkouts_cache() {
    let t = trees();
    let cache = t.staging.with_file_name("cache");
    let long_ago = SystemTime::now() - Duration::from_secs(1000);
    for (entry, old) in [
        ("wire/aaaa", true),
        ("wire/bbbb", false),
        ("wire/.rendering.x", false),
        ("engine/cccc", false),
    ] {
        write(cache.join(entry).join("out.ts"), "new");
        if old {
            let folder = File::open(cache.join(entry)).unwrap();
            folder.set_modified(long_ago).unwrap();
        }
    }
    let theirs = t.checkout.join(".git/lucidos-codegen");
    write(theirs.join("engine/cccc/out.ts"), "already there");
    let copy = || async {
        copy_codegen_cache(&cache, &t.checkout, &t.staging, &Sandbox::unsandboxed())
            .await
            .unwrap()
    };
    copy().await;
    copy().await;
    let names = |step: &str| -> Vec<_> {
        std::fs::read_dir(theirs.join(step))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect()
    };
    assert_eq!(names("wire"), ["bbbb"]);
    assert_eq!(names("engine"), ["cccc"]);
    let text = |rel: &str| std::fs::read_to_string(theirs.join(rel)).unwrap();
    assert_eq!(text("wire/bbbb/out.ts"), "new");
    assert_eq!(text("engine/cccc/out.ts"), "already there");
}
