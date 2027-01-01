use std::path::{Path, PathBuf};

use crate::core::contained_path::join_data_contained;
use crate::core::{plugin_media, DATA_DIR};
use crate::engine::pending_plugins::UpdatePlan;

use super::{is_safe_data_path, merge};

/// INVARIANT: No plugin step writes or deletes through a link that leaves the
/// top-level `data/` folder a path is filed under. A linked `data/` is fine.
pub(super) fn inside_data(data_dir: &Path, rel: &str) -> Result<PathBuf, String> {
    join_data_contained(data_dir, rel).ok_or_else(|| {
        let folder = rel.split('/').next().unwrap_or(rel);
        format!(
            "'{DATA_DIR}/{rel}' leads out of '{DATA_DIR}/{folder}' through a link. Plugins only \
             write and delete inside the workspace's own folders. Remove the link, then try again."
        )
    })
}

fn media_path(plugin_id: &str) -> String {
    format!("{}/{plugin_id}", plugin_media::INSTALLED_DIR)
}

pub(super) fn check_install(
    workspace_path: &Path,
    plugin_id: &str,
    version: &str,
    plan: &UpdatePlan,
) -> Result<(), String> {
    let data_dir = workspace_path.join(DATA_DIR);
    let mut paths: Vec<String> = plan.watched.iter().map(|(rel, _)| rel.clone()).collect();
    paths.extend(plan.removes().into_iter().filter(|r| is_safe_data_path(r)));
    if plan.may_save_copies() {
        paths.push(merge::free_save_dir(&data_dir, plugin_id, version));
    }
    paths.push(media_path(plugin_id));
    check(&data_dir, &paths)
}

pub(super) fn check_uninstall(
    workspace_path: &Path,
    plugin_id: &str,
    files_present: &[String],
) -> Result<(), String> {
    let mut paths: Vec<String> = files_present
        .iter()
        .filter(|rel| is_safe_data_path(rel))
        .cloned()
        .collect();
    if plugin_media::is_folder_name(plugin_id) {
        paths.push(media_path(plugin_id));
    }
    check(&workspace_path.join(DATA_DIR), &paths)
}

fn check(data_dir: &Path, paths: &[String]) -> Result<(), String> {
    paths
        .iter()
        .try_for_each(|rel| inside_data(data_dir, rel).map(|_| ()))
}
