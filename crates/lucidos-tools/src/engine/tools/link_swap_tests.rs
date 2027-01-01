use super::engine_on;
use crate::core::pinned_path::swap_hook::before_use;
use crate::engine::tools::files::FileToolExt as _;
use crate::engine::tools::http::ToolsHttpExt as _;
use crate::engine::tools::image::ImageExt as _;
use crate::engine::tools::import::ImportExt as _;
use crate::engine::LucidosEngine;
use crate::test_support::{setup_test_db, teardown_test_db};
use serde_json::json;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

const HIDDEN: &str = "hidden words";

/// One checked folder, and an outside folder that takes its place mid-use.
struct SwappedFolder {
    folder: PathBuf,
    aside: PathBuf,
    outside: tempfile::TempDir,
}

impl SwappedFolder {
    fn new(folder: PathBuf, files: &[&str]) -> Self {
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        for file in files {
            std::fs::write(folder.join(file), "ordinary words").unwrap();
            std::fs::write(outside.path().join(file), HIDDEN).unwrap();
        }
        let aside = folder.with_extension("aside");
        Self {
            folder,
            aside,
            outside,
        }
    }

    /// Swap the folder just before use number `nth` of `file`, counted from 0.
    fn arm(&self, file: &str, nth: usize) {
        let (folder, aside) = (self.folder.clone(), self.aside.clone());
        let target = self.outside.path().to_path_buf();
        let swap = move || {
            std::fs::rename(&folder, aside).unwrap();
            symlink(target, folder).unwrap();
        };
        before_use(&self.folder.join(file), nth, swap);
    }

    fn assert_refused(&self, what: &str, reply: &str, files: &[&str]) {
        assert!(self.folder.is_symlink(), "{what}: the swap never ran");
        assert!(!reply.contains(HIDDEN), "{what} leaked: {reply}");
        assert!(!reply.contains("[ACTION COMPLETED]"), "{what}: {reply}");
        let mut left: Vec<_> = std::fs::read_dir(self.outside.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, files, "{what} changed the outside folder");
        for file in files {
            let text = std::fs::read_to_string(self.outside.path().join(file)).unwrap();
            assert_eq!(text, HIDDEN, "{what} wrote through the link");
        }
    }

    fn restore(&self) {
        std::fs::remove_file(&self.folder).unwrap();
        std::fs::rename(&self.aside, &self.folder).unwrap();
    }
}

fn text<T: ToString, E: ToString>(result: Result<T, E>) -> String {
    result.map_or_else(|e| e.to_string(), |t| t.to_string())
}

async fn with_engine<F: std::future::Future>(
    workspace: &Path,
    run: impl FnOnce(std::sync::Arc<LucidosEngine>) -> F,
) {
    let (pool, db) = setup_test_db().await;
    let engine = std::sync::Arc::new(engine_on(&db, workspace).await);
    run(engine.clone()).await;
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn no_file_tool_follows_a_folder_swapped_for_a_link() {
    let ws = tempfile::tempdir().unwrap();
    let note = "knowhow/sub/note.md";
    let calls = [
        (
            "write_file",
            0,
            json!({ "path": note, "content": "planted" }),
        ),
        (
            "write_file",
            1,
            json!({ "path": note, "content": "planted" }),
        ),
        (
            "edit_file",
            0,
            json!({ "path": note, "old_string": "ordinary", "new_string": "planted" }),
        ),
        (
            "edit_file",
            1,
            json!({ "path": note, "old_string": "ordinary", "new_string": "planted" }),
        ),
        (
            "edit_file",
            2,
            json!({ "path": note, "old_string": "ordinary", "new_string": "planted" }),
        ),
        (
            "copy_file",
            0,
            json!({ "source": "knowhow/seed.md", "destination": note }),
        ),
        (
            "copy_file",
            1,
            json!({ "source": "knowhow/seed.md", "destination": note }),
        ),
        (
            "copy_file",
            0,
            json!({ "source": note, "destination": "knowhow/copied.md" }),
        ),
        ("delete_file", 0, json!({ "path": note })),
        ("delete_file", 1, json!({ "path": note })),
        ("read_file", 0, json!({ "path": note })),
        ("grep_files", 0, json!({ "pattern": "words" })),
    ];
    with_engine(ws.path(), |engine| async move {
        let knowhow = engine.workspace_path().join("data/knowhow");
        let sub = SwappedFolder::new(knowhow.join("sub"), &["note.md"]);
        std::fs::write(knowhow.join("seed.md"), "planted").unwrap();
        for (tool, nth, args) in calls {
            sub.arm("note.md", nth);
            let result = engine
                .execute_file_tool(tool, &args, uuid::Uuid::new_v4(), None)
                .await;
            let what = format!("{tool} at use {nth} with {args}");
            sub.assert_refused(&what, &text(result), &["note.md"]);
            assert!(
                !std::fs::read_to_string(knowhow.join("copied.md"))
                    .is_ok_and(|copied| copied.contains(HIDDEN)),
                "{what} copied the hidden file"
            );
            sub.restore();
        }
    })
    .await;
}

#[tokio::test]
async fn an_import_never_comes_from_a_folder_swapped_for_a_link() {
    let ws = tempfile::tempdir().unwrap();
    let host = tempfile::tempdir().unwrap();
    with_engine(ws.path(), |engine| async move {
        let imported = engine.workspace_path().join("data/artifacts/imported");
        let import = async |source: PathBuf| {
            let args = json!({ "source_path": source });
            let thread = uuid::Uuid::new_v4();
            engine
                .execute_import_tool("import_file", &args, "", thread)
                .await
        };
        let files = ["note.md", "shot.png"];
        let folder = SwappedFolder::new(host.path().join("folder"), &files);
        for file in files {
            folder.arm(file, 0);
            let reply = text(import(folder.folder.join(file)).await);
            folder.assert_refused(file, &reply, &files);
            assert!(!imported.join(file).exists(), "{file} was imported");
            folder.restore();
        }

        let link = host.path().join("linked.md");
        symlink(folder.folder.join("note.md"), &link).unwrap();
        import(link).await.unwrap();
        let landed = std::fs::read_to_string(imported.join("linked.md")).unwrap();
        assert_eq!(landed, "ordinary words");

        let missing = text(import(host.path().join("gone.md")).await);
        assert!(missing.contains("File not found"), "{missing}");
        let not_a_file = text(import(folder.folder.clone()).await);
        assert!(not_a_file.contains("Not a file"), "{not_a_file}");
    })
    .await;
}

#[tokio::test]
async fn an_image_input_never_comes_from_a_folder_swapped_for_a_link() {
    let ws = tempfile::tempdir().unwrap();
    with_engine(ws.path(), |engine| async move {
        let folder = engine.workspace_path().join("data/artifacts/shots");
        let shots = SwappedFolder::new(folder, &["a.png"]);
        shots.arm("a.png", 0);
        let bytes = engine
            .resolve_image_reference("artifacts/shots/a.png", uuid::Uuid::new_v4())
            .await
            .map(|bytes| String::from_utf8(bytes).unwrap());
        assert!(bytes.is_err());
        shots.assert_refused("the image input", &text(bytes), &["a.png"]);
    })
    .await;
}

#[tokio::test]
async fn a_saved_reply_never_lands_through_a_folder_swapped_for_a_link() {
    let ws = tempfile::tempdir().unwrap();
    let app = axum::Router::new().fallback(|| async { "planted" });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    with_engine(ws.path(), |engine| async move {
        let folder = engine.workspace_path().join(".lucidos/tmp/replies");
        let replies = SwappedFolder::new(folder, &["reply.txt"]);
        replies.arm("reply.txt", 0);
        let client = reqwest::Client::builder()
            .no_proxy()
            .resolve("api.example.com", addr)
            .build()
            .unwrap();
        let args = json!({
            "method": "GET",
            "url": format!("http://api.example.com:{}/", addr.port()),
            "temp_path": "replies/reply.txt",
        });
        let result = engine
            .execute_http_tool_with_client(&args, uuid::Uuid::new_v4(), client)
            .await
            .map(|reply| reply.text);
        assert!(result.is_err());
        replies.assert_refused("http_request", &text(result), &["reply.txt"]);
    })
    .await;
    server.abort();
}

#[tokio::test]
async fn a_clone_never_starts_in_a_folder_swapped_for_a_link() {
    let ws = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    git2::Repository::init(source.path()).unwrap();
    with_engine(ws.path(), |engine| async move {
        let folder = engine.workspace_path().join(".lucidos/tmp/clones");
        let clones = SwappedFolder::new(folder, &[]);
        clones.arm("repo", 0);
        let args = json!({
            "url": source.path(),
            "destination": ".lucidos/tmp/clones/repo",
        });
        let result = engine
            .execute_import_tool("git_clone", &args, "", uuid::Uuid::new_v4())
            .await;
        assert!(result.is_err());
        clones.assert_refused("git_clone", &text(result), &[]);
    })
    .await;
}

#[test]
fn the_text_beside_a_pdf_never_comes_from_a_private_path() {
    let tmp = tempfile::tempdir().unwrap();
    let top = tmp.path().canonicalize().unwrap();
    let (artifacts, vault) = (top.join("ws/data/artifacts"), top.join("vault"));
    for dir in [&artifacts, &vault, &top.join("ws/.lucidos")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(artifacts.join("doc.pdf"), "%PDF").unwrap();
    std::fs::write(vault.join("key"), HIDDEN).unwrap();
    symlink(vault.join("key"), artifacts.join("doc.pdf.txt")).unwrap();
    lucidos_home::private::replace_paths(
        &lucidos_home::private::workspace_paths_file(&top.join("ws")),
        &[],
        &[vault],
    )
    .unwrap();

    let access = super::FileAccessCheck::for_workspace(&top.join("ws"));
    let pdf = super::pin(&artifacts.join("doc.pdf"));
    let reply = text(super::read_resolved_file(
        "artifacts/doc.pdf",
        &pdf,
        &access,
        &json!({}),
    ));

    assert!(!reply.contains(HIDDEN), "{reply}");
}
