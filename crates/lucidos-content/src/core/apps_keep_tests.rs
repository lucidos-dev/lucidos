use super::tests::app_and_widget;
use super::*;
use crate::test_support::{commit_count, git_history, MockEventEmitter};

const EDIT: &str = "an edit nobody committed";
const APP: &str = "habit-tracker";
const WIDGET: &str = "fare-grid";

type BoxError = Box<dyn std::error::Error + Send + Sync>;

struct Workspace {
    dir: tempfile::TempDir,
    apps: AppManager,
    bus: MockEventEmitter,
}

/// One change per app writer, with the file each one replaces or deletes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    Source,
    Details,
    Reuse,
    CreateOverLeftovers,
    DeleteApp,
    DeleteWidgets,
}

const CHANGES: [Change; 6] = [
    Change::Source,
    Change::Details,
    Change::Reuse,
    Change::CreateOverLeftovers,
    Change::DeleteApp,
    Change::DeleteWidgets,
];

impl Change {
    fn file(self) -> &'static str {
        match self {
            Self::Source | Self::DeleteApp => "habit-tracker/index.html",
            Self::Details => "habit-tracker/manifest.json",
            Self::Reuse => "fare-grid/manifest.json",
            Self::CreateOverLeftovers => "half-built/index.html",
            Self::DeleteWidgets => "fare-grid/index.html",
        }
    }

    /// An edit the writer can still read: a manifest stays a manifest.
    fn edit(self) -> String {
        match self {
            Self::Details => format!(r#"{{"name":"{EDIT}"}}"#),
            Self::Reuse => format!(r#"{{"name":"{EDIT}","kind":"widget"}}"#),
            _ => EDIT.to_string(),
        }
    }
}

impl Workspace {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let apps = AppManager::create_for_test(dir.path()).unwrap();
        let bus = MockEventEmitter::new();
        app_and_widget(&apps, &bus).await;
        Self { dir, apps, bus }
    }

    fn file(&self, app_path: &str) -> PathBuf {
        self.dir.path().join("data/apps").join(app_path)
    }

    fn put(&self, app_path: &str, text: &str) {
        let file = self.file(app_path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    fn history(&self, app_path: &str) -> Vec<String> {
        git_history(self.dir.path(), &format!("data/apps/{app_path}"))
    }

    async fn save(&self, files: &[(&str, &str)]) -> Result<(), BoxError> {
        let files: Vec<(String, String)> = files
            .iter()
            .map(|(name, text)| (name.to_string(), text.to_string()))
            .collect();
        self.apps
            .write_app_source(&self.bus, APP, &files, None)
            .await
            .map(drop)
    }

    async fn make(&self, change: Change) -> Result<(), BoxError> {
        let (apps, bus) = (&self.apps, &self.bus);
        match change {
            Change::Source => self.save(&[("index.html", "new")]).await,
            Change::Details => apps
                .update_app_metadata(bus, APP, "New", "", None)
                .await
                .map(drop),
            Change::Reuse => apps
                .set_widget_reusable(bus, WIDGET, true, None)
                .await
                .map(drop),
            Change::CreateOverLeftovers => apps
                .create_app(bus, "half-built", "Half", "", "new", NewAppKind::App)
                .await
                .map(drop),
            Change::DeleteApp => apps.delete_app(bus, APP, None).await.map(drop),
            Change::DeleteWidgets => apps
                .delete_widgets(bus, &[WIDGET.to_string()], None)
                .await
                .map(drop),
        }
    }
}

#[tokio::test]
async fn every_app_writer_keeps_an_uncommitted_edit_in_history() {
    for change in CHANGES {
        let ws = Workspace::new().await;
        ws.put(change.file(), &change.edit());

        ws.make(change).await.unwrap();

        let texts = ws.history(change.file());
        assert!(
            texts.contains(&change.edit()),
            "{change:?} lost it: {texts:?}"
        );
        let now = std::fs::read_to_string(ws.file(change.file())).unwrap_or_default();
        assert_ne!(now, change.edit(), "{change:?} changed nothing");
    }
}

#[tokio::test]
async fn a_version_that_cannot_be_kept_stops_every_app_writer() {
    for change in CHANGES {
        let ws = Workspace::new().await;
        ws.put(change.file(), &change.edit());
        std::fs::write(ws.dir.path().join(".git/index.lock"), "").unwrap();
        let announced = ws.bus.emitted().len();

        let refusal = ws.make(change).await.unwrap_err().to_string();

        assert!(refusal.contains("Nothing was "), "{change:?}: {refusal}");
        let now = std::fs::read_to_string(ws.file(change.file())).unwrap();
        assert_eq!(now, change.edit(), "{change:?} changed the file");
        assert_eq!(
            ws.bus.emitted().len(),
            announced,
            "{change:?} was announced"
        );
    }
}

#[tokio::test]
async fn an_app_write_over_a_committed_file_adds_one_commit() {
    let ws = Workspace::new().await;
    for change in [Change::Source, Change::Details, Change::Reuse] {
        let before = commit_count(ws.dir.path());
        ws.make(change).await.unwrap();
        assert_eq!(commit_count(ws.dir.path()), before + 1, "{change:?}");
    }
}

#[tokio::test]
async fn a_source_batch_is_kept_before_its_first_file_changes() {
    use std::os::unix::fs::PermissionsExt;
    let ws = Workspace::new().await;
    ws.put("habit-tracker/index.html", EDIT);
    ws.put("habit-tracker/style.css", EDIT);
    let unreadable = ws.file("habit-tracker/style.css");
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o200)).unwrap();
    if std::fs::read(&unreadable).is_ok() {
        return;
    }

    let refused = ws
        .save(&[("index.html", "new"), ("style.css", "new")])
        .await;

    assert!(refused.is_err());
    let first = std::fs::read_to_string(ws.file("habit-tracker/index.html")).unwrap();
    assert_eq!(first, EDIT);
}

#[tokio::test]
async fn an_ignored_app_file_is_named_and_never_committed() {
    let ws = Workspace::new().await;
    std::fs::write(ws.dir.path().join("data/.gitignore"), "*.secret.js\n").unwrap();
    let ignored = "habit-tracker/a.secret.js";
    ws.put(ignored, EDIT);
    let files = [("a.secret.js".to_string(), "new".to_string())];

    let written = ws
        .apps
        .write_app_source(&ws.bus, APP, &files, None)
        .await
        .unwrap();
    let deleted = ws.apps.delete_app(&ws.bus, APP, None).await.unwrap();
    ws.put("fare-grid/a.secret.js", EDIT);
    let widgets = [WIDGET.to_string()];
    let (_, gone) = ws
        .apps
        .delete_widgets(&ws.bus, &widgets, None)
        .await
        .unwrap();

    for not_kept in [written.not_kept, deleted.not_kept, gone] {
        let note = not_kept.note().expect("the loss is told");
        assert!(note.contains("a.secret.js"), "{note}");
    }
    assert!(ws.history(ignored).is_empty());
}

#[tokio::test]
async fn deleting_a_linked_app_removes_the_link_from_history() {
    let ws = Workspace::new().await;
    std::os::unix::fs::symlink(APP, ws.file("alias")).unwrap();

    ws.apps.delete_app(&ws.bus, "alias", None).await.unwrap();

    let repo = git2::Repository::open(ws.dir.path()).unwrap();
    let head = repo.head().unwrap().peel_to_tree().unwrap();
    assert!(head.get_path(Path::new("data/apps/alias")).is_err());
    assert!(ws.file(APP).join("index.html").exists());
}
