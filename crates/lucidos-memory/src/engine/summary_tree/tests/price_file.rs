use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use serde_json::json;

use crate::llm::model_prices::{price_of, read_overrides_from, OVERRIDE_PATH};

static WORKSPACE: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let workspace = tempfile::tempdir().unwrap();
    read_overrides_from(workspace.path().to_path_buf());
    workspace
});

static ONE: Mutex<()> = Mutex::new(());

/// INVARIANT: The workspace's price file, for as long as the value lives. The
/// process reads one file, so one test at a time holds it.
pub(crate) struct PriceFile {
    path: PathBuf,
    _one: MutexGuard<'static, ()>,
}

impl PriceFile {
    pub(crate) fn pricing(model: &str, usd_per_million: f64) -> Self {
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let path = WORKSPACE.path().join(OVERRIDE_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let card = json!([{
            "uncached_in": usd_per_million, "cache_write": usd_per_million,
            "cache_read": usd_per_million, "out": usd_per_million, "source": "test",
        }]);
        std::fs::write(&path, json!({"models": {model: card}}).to_string()).unwrap();
        let file = Self { path, _one };
        assert_eq!(
            price_of(model).map(|p| p.input),
            Some(usd_per_million),
            "the merged table reads the file"
        );
        file
    }
}

impl Drop for PriceFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
