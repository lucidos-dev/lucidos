use super::*;

const LAYOUT: BinaryLayout = BinaryLayout {
    archive_root: "pi",
    executable: "pi",
};

async fn install_release(
    root: &Path,
    base: &str,
    version: &str,
    file_name: &str,
    sha256: &str,
    size_bytes: u64,
    progress: impl FnMut(DownloadProgress),
) -> Result<InstalledBinary, InstallError> {
    LAYOUT
        .install_release(
            root,
            base,
            &ReleaseArchive {
                version,
                file_name,
                sha256,
                size_bytes,
            },
            progress,
        )
        .await
}

fn installed(root: &Path) -> Result<Option<InstalledBinary>, InstallError> {
    LAYOUT.installed(root)
}

fn remove(root: &Path) -> Result<(), InstallError> {
    LAYOUT.remove(root)
}
use axum::{body::Body, http::Response, routing::get, Router};
use tokio::io::AsyncWriteExt;

struct Server {
    base: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(bytes: Vec<u8>, redirect: Option<String>, extra_length: usize) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/*path",
        get(move || {
            let bytes = bytes.clone();
            let redirect = redirect.clone();
            async move {
                if let Some(location) = redirect {
                    Response::builder()
                        .status(302)
                        .header("location", location)
                        .body(Body::empty())
                        .unwrap()
                } else {
                    Response::builder()
                        .header("content-length", bytes.len() + extra_length)
                        .body(Body::from(bytes))
                        .unwrap()
                }
            }
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Server { base, task }
}

#[derive(Clone, Copy)]
enum Entry<'a> {
    File(&'a str, &'a [u8]),
    Symlink(&'a str, &'a str),
    Hardlink(&'a str, &'a str),
}

async fn archive(entries: &[Entry<'_>]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for entry in entries {
        let (name, data, kind, link) = match entry {
            Entry::File(name, data) => (*name, *data, tar::EntryType::Regular, None),
            Entry::Symlink(name, target) => {
                (*name, &[][..], tar::EntryType::Symlink, Some(*target))
            }
            Entry::Hardlink(name, target) => (*name, &[][..], tar::EntryType::Link, Some(*target)),
        };
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        header.set_entry_type(kind);
        // Raw names deliberately bypass tar's writer-side traversal guard.
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        if let Some(target) = link {
            header.set_link_name(target).unwrap();
        }
        header.set_cksum();
        builder.append(&header, data).unwrap();
    }
    let tar = builder.into_inner().unwrap();
    let mut gzip = async_compression::tokio::write::GzipEncoder::new(Vec::new());
    gzip.write_all(&tar).await.unwrap();
    gzip.shutdown().await.unwrap();
    gzip.into_inner()
}

fn files() -> Vec<Entry<'static>> {
    vec![
        Entry::File("pi/pi", b"#!/bin/sh\n"),
        Entry::File("pi/package.json", br#"{"version":"0.0.1"}"#),
        Entry::File("pi/assets/example", b"asset"),
        Entry::File("pi/native/example", b"native"),
        Entry::File("pi/theme/example", b"theme"),
        Entry::File("pi/export-html/example", b"export"),
        Entry::File("pi/example.wasm", b"wasm"),
    ]
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Room for any fixture archive, for the tests that are not about the size cap.
const ROOMY: u64 = 1024 * 1024;

async fn fixture_install(
    root: &Path,
    server: &Server,
    hash: &str,
) -> Result<InstalledBinary, InstallError> {
    install_release(
        root,
        &server.base,
        "0.0.1",
        "fixture.tar.gz",
        hash,
        ROOMY,
        |_| {},
    )
    .await
}

fn assert_empty(root: &Path) {
    assert!(installed(root).unwrap().is_none());
    fn visit(path: &Path) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                visit(&entry.path());
            } else {
                assert_eq!(
                    entry.file_name(),
                    ".install.lock",
                    "unpacked or temporary file survived: {:?}",
                    entry.path()
                );
            }
        }
    }
    visit(root);
}

#[tokio::test]
async fn success_preserves_tree_and_reports_progress_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let bytes = archive(&files()).await;
    let hash = digest(&bytes);
    let len = bytes.len() as u64;
    let server = serve(bytes, None, 0).await;
    let mut progress = Vec::new();
    let result = install_release(
        root.path(),
        &server.base,
        "0.0.1",
        "fixture.tar.gz",
        &hash,
        len,
        |p| progress.push(p),
    )
    .await
    .unwrap();
    assert_eq!(installed(root.path()).unwrap(), Some(result.clone()));
    assert_eq!(result.version, "0.0.1");
    assert_eq!(result.sha256, hash);
    assert!(result.binary.is_file());
    for (path, expected) in [
        ("assets/example", "asset"),
        ("native/example", "native"),
        ("theme/example", "theme"),
        ("export-html/example", "export"),
        ("example.wasm", "wasm"),
    ] {
        assert_eq!(
            fs::read_to_string(result.binary.parent().unwrap().join(path)).unwrap(),
            expected
        );
    }
    assert_eq!(progress.first().unwrap().downloaded_bytes, 0);
    assert_eq!(progress.last().unwrap().downloaded_bytes, len);
    assert_eq!(progress.last().unwrap().total_bytes, Some(len));
    let invalid_base = install_release(
        root.path(),
        "file:///invalid",
        "0.0.1",
        "fixture.tar.gz",
        &hash,
        len,
        |_| {},
    )
    .await;
    assert!(matches!(invalid_base, Err(InstallError::InvalidUrl)));
    assert_eq!(installed(root.path()).unwrap(), Some(result));
}

#[tokio::test]
async fn a_download_declared_larger_than_the_pin_is_refused_before_its_first_byte() {
    let root = tempfile::tempdir().unwrap();
    let bytes = archive(&files()).await;
    let hash = digest(&bytes);
    let pinned = bytes.len() as u64 - 1;
    let server = serve(bytes, None, 0).await;
    let mut progress = Vec::new();
    let refused = install_release(
        root.path(),
        &server.base,
        "0.0.1",
        "fixture.tar.gz",
        &hash,
        pinned,
        |p| progress.push(p),
    )
    .await;
    assert!(matches!(refused, Err(InstallError::TooLarge { limit }) if limit == pinned));
    assert!(progress.is_empty(), "no download started");
    assert_empty(root.path());
}

#[tokio::test]
async fn a_download_of_unknown_length_stops_at_the_pinned_size() {
    use futures::StreamExt;
    const CHUNK: &[u8] = &[0; 1024];
    let root = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/*path",
        get(|| async { Body::from_stream(futures::stream::repeat(CHUNK).map(Ok::<_, io::Error>)) }),
    );
    let _server = Server {
        base: base.clone(),
        task: tokio::spawn(async move { axum::serve(listener, router).await.unwrap() }),
    };
    let pinned = 4 * CHUNK.len() as u64;
    let mut written = 0;
    let refused = tokio::time::timeout(
        Duration::from_secs(10),
        install_release(
            root.path(),
            &base,
            "0.0.1",
            "fixture.tar.gz",
            &digest(b"unused"),
            pinned,
            |p| {
                assert!(p.total_bytes.is_none());
                written = p.downloaded_bytes;
            },
        ),
    )
    .await
    .expect("an endless download stops at the pinned size");
    assert!(matches!(refused, Err(InstallError::TooLarge { limit }) if limit == pinned));
    assert!(written <= pinned, "{written} bytes were written");
    assert_empty(root.path());
}

#[tokio::test]
async fn a_failed_download_names_its_cause() {
    let root = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let error = install_release(
        root.path(),
        &base,
        "0.0.1",
        "fixture.tar.gz",
        &digest(b"unused"),
        ROOMY,
        |_| {},
    )
    .await
    .unwrap_err();
    let InstallError::Download(transport) = &error else {
        panic!("expected a download failure: {error}");
    };
    let mut root_cause: &dyn std::error::Error = transport;
    while let Some(cause) = root_cause.source() {
        root_cause = cause;
    }
    let (shown, cause) = (error.to_string(), root_cause.to_string());
    assert!(shown.contains(&cause), "`{shown}` leaves out `{cause}`");
}

#[tokio::test]
async fn wrong_hash_and_truncated_download_leave_no_unpacked_tree() {
    let root = tempfile::tempdir().unwrap();
    let bytes = archive(&files()).await;
    let hash = digest(&bytes);
    let server = serve(bytes.clone(), None, 0).await;
    assert!(matches!(
        fixture_install(root.path(), &server, &digest(b"other bytes")).await,
        Err(InstallError::HashMismatch { .. })
    ));
    assert_empty(root.path());
    let truncated = serve(bytes[..bytes.len() / 2].to_vec(), None, 0).await;
    assert!(matches!(
        fixture_install(root.path(), &truncated, &hash).await,
        Err(InstallError::HashMismatch { .. })
    ));
    assert_empty(root.path());
    let disconnected = serve(bytes, None, 100).await;
    assert!(fixture_install(root.path(), &disconnected, &hash)
        .await
        .is_err());
    assert_empty(root.path());
}

#[tokio::test]
async fn redirects_follow_across_hosts_but_never_bypass_hash() {
    let root = tempfile::tempdir().unwrap();
    let bytes = archive(&files()).await;
    let hash = digest(&bytes);
    let other_host = serve(b"other bytes".to_vec(), None, 0).await;
    let redirected = serve(
        Vec::new(),
        Some(format!(
            "{}/fixture.tar.gz",
            other_host.base.replace("127.0.0.1", "localhost")
        )),
        0,
    )
    .await;
    assert!(matches!(
        fixture_install(root.path(), &redirected, &hash).await,
        Err(InstallError::HashMismatch { .. })
    ));
    assert_empty(root.path());
    let good = serve(bytes, None, 0).await;
    let redirected = serve(
        Vec::new(),
        Some(format!(
            "{}/fixture.tar.gz",
            good.base.replace("127.0.0.1", "localhost")
        )),
        0,
    )
    .await;
    fixture_install(root.path(), &redirected, &hash)
        .await
        .unwrap();
}

#[tokio::test]
async fn unsafe_archives_are_refused_and_cleaned() {
    for entry in [
        Entry::File("pi/../../escape", b"bad"),
        Entry::File("/escape", b"bad"),
        Entry::File("other/file", b"bad"),
        Entry::Symlink("pi/escape", "../../escape"),
        Entry::Symlink("pi/escape", "/escape"),
        Entry::Hardlink("pi/escape", "../escape"),
        Entry::Hardlink("pi/escape", "/escape"),
    ] {
        let outer = tempfile::tempdir().unwrap();
        let root = outer.path().join("install");
        let mut entries = files();
        entries.push(entry);
        let bytes = archive(&entries).await;
        let hash = digest(&bytes);
        let server = serve(bytes, None, 0).await;
        assert!(matches!(
            fixture_install(&root, &server, &hash).await,
            Err(InstallError::UnsafeArchive(_))
        ));
        assert_empty(&root);
        assert!(!outer.path().join("escape").exists());
    }
}

#[tokio::test]
async fn internal_links_are_preserved_and_link_ancestors_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let mut entries = files();
    entries.push(Entry::Symlink("pi/assets/link", "../example.wasm"));
    entries.push(Entry::Hardlink("pi/hardlink", "pi/example.wasm"));
    let bytes = archive(&entries).await;
    let hash = digest(&bytes);
    let server = serve(bytes, None, 0).await;
    let result = fixture_install(root.path(), &server, &hash).await.unwrap();
    assert_eq!(
        fs::read(result.binary.parent().unwrap().join("assets/link")).unwrap(),
        b"wasm"
    );
    assert_eq!(
        fs::read(result.binary.parent().unwrap().join("hardlink")).unwrap(),
        b"wasm"
    );
}

#[tokio::test]
async fn corrupt_verified_gzip_or_missing_binary_never_publishes() {
    let root = tempfile::tempdir().unwrap();
    let bytes = archive(&files()).await;
    for bytes in [
        bytes[..bytes.len() / 2].to_vec(),
        archive(&[Entry::File("pi/package.json", br#"{"version":"0.0.1"}"#)]).await,
    ] {
        let hash = digest(&bytes);
        let server = serve(bytes, None, 0).await;
        assert!(fixture_install(root.path(), &server, &hash).await.is_err());
        assert_empty(root.path());
    }
}

#[tokio::test]
async fn interrupted_install_cleans_staging_and_preserves_previous_install() {
    let root = tempfile::tempdir().unwrap();
    let bytes = archive(&files()).await;
    let hash = digest(&bytes);
    let server = serve(bytes, None, 0).await;
    let previous = fixture_install(root.path(), &server, &hash).await.unwrap();
    let stale = root.path().join(".pi-install-interrupted");
    fs::create_dir_all(stale.join("payload/pi")).unwrap();
    fs::write(stale.join("archive.part"), b"partial").unwrap();
    fs::write(stale.join("payload/pi/pi"), b"partial executable").unwrap();
    assert!(fixture_install(root.path(), &server, &digest(b"wrong"))
        .await
        .is_err());
    assert!(!stale.exists());
    assert_eq!(installed(root.path()).unwrap(), Some(previous.clone()));
    let next = fixture_install(root.path(), &server, &hash).await.unwrap();
    assert_eq!(installed(root.path()).unwrap(), Some(next));
    assert!(previous.binary.exists());
}

#[tokio::test]
async fn remove_is_idempotent_and_lock_serializes_mutations() {
    let root = tempfile::tempdir().unwrap();
    let bytes = archive(&files()).await;
    let hash = digest(&bytes);
    let server = serve(bytes, None, 0).await;
    let result = fixture_install(root.path(), &server, &hash).await.unwrap();
    let lock = lock_root(root.path()).unwrap();
    assert!(matches!(remove(root.path()), Err(InstallError::Busy)));
    assert!(matches!(
        fixture_install(root.path(), &server, &hash).await,
        Err(InstallError::Busy)
    ));
    drop(lock);
    remove(root.path()).unwrap();
    assert!(!result.binary.exists());
    assert_empty(root.path());
    remove(root.path()).unwrap();
    assert_empty(root.path());
}

#[tokio::test]
async fn link_chains_cannot_escape_or_create_files_through_ancestors() {
    for extra in [
        vec![
            Entry::Symlink("pi/assets/up", ".."),
            Entry::Symlink("pi/leak", "assets/up/.."),
        ],
        vec![
            Entry::Symlink("pi/alias", "assets"),
            Entry::Symlink("pi/alias/new/link", "../../example.wasm"),
        ],
        vec![
            Entry::Symlink("pi/assets/up", ".."),
            Entry::Hardlink("pi/leak", "pi/assets/up/.."),
        ],
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut entries = files();
        entries.extend(extra);
        let bytes = archive(&entries).await;
        let hash = digest(&bytes);
        let server = serve(bytes, None, 0).await;
        assert!(matches!(
            fixture_install(root.path(), &server, &hash).await,
            Err(InstallError::UnsafeArchive(_))
        ));
        assert_empty(root.path());
    }
}

#[tokio::test]
async fn failure_to_publish_removes_the_verified_candidate() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("current")).unwrap();
    let bytes = archive(&files()).await;
    let hash = digest(&bytes);
    let server = serve(bytes, None, 0).await;
    assert!(fixture_install(root.path(), &server, &hash).await.is_err());
    assert_eq!(
        fs::read_dir(root.path().join("releases")).unwrap().count(),
        0
    );
    assert!(fs::read_dir(root.path()).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(&LAYOUT.staging_prefix())));
}

#[tokio::test]
async fn cancelled_download_leaves_no_tree_and_retry_succeeds() {
    use futures::StreamExt;
    let root = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/*path",
        get(|| async {
            Body::from_stream(
                futures::stream::once(async { Ok::<_, io::Error>(&b"partial"[..]) })
                    .chain(futures::stream::pending()),
            )
        }),
    );
    let server = Server {
        base: base.clone(),
        task: tokio::spawn(async move { axum::serve(listener, router).await.unwrap() }),
    };
    let (sent, received) = tokio::sync::oneshot::channel();
    let path = root.path().to_path_buf();
    let task = tokio::spawn(async move {
        let mut sent = Some(sent);
        install_release(
            &path,
            &base,
            "0.0.1",
            "fixture.tar.gz",
            &digest(b"unused"),
            ROOMY,
            |p| {
                if p.downloaded_bytes > 0 {
                    assert!(p.total_bytes.is_none());
                    if let Some(sent) = sent.take() {
                        sent.send(()).unwrap();
                    }
                }
            },
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(10), received)
        .await
        .unwrap()
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_empty(root.path());
    drop(server);
    let bytes = archive(&files()).await;
    let hash = digest(&bytes);
    let server = serve(bytes, None, 0).await;
    fixture_install(root.path(), &server, &hash).await.unwrap();
}

#[test]
fn releasing_a_root_lock_does_not_wait_for_inherited_descriptors() {
    let root = tempfile::tempdir().unwrap();
    let lock = lock_root(root.path()).unwrap();
    let inherited = lock.0.try_clone().unwrap();
    assert!(matches!(lock_root(root.path()), Err(InstallError::Busy)));
    drop(lock);
    let _next = lock_root(root.path()).unwrap();
    drop(inherited);
}

#[tokio::test]
async fn a_managed_binary_can_use_its_own_archive_layout() {
    let root = tempfile::tempdir().unwrap();
    let bytes = archive(&[
        Entry::File("example/tool", b"#!/bin/sh\n"),
        Entry::File("example/package.json", br#"{"version":"0.0.1"}"#),
    ])
    .await;
    let hash = digest(&bytes);
    let server = serve(bytes, None, 0).await;
    let layout = BinaryLayout {
        archive_root: "example",
        executable: "tool",
    };
    let installed = layout
        .install_release(
            root.path(),
            &server.base,
            &ReleaseArchive {
                version: "0.0.1",
                file_name: "fixture.tar.gz",
                sha256: &hash,
                size_bytes: ROOMY,
            },
            |_| {},
        )
        .await
        .unwrap();
    assert!(installed.binary.ends_with("example/tool"));
    assert_eq!(layout.installed(root.path()).unwrap(), Some(installed));
}
