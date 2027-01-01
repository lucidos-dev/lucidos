fn commits_from_head(root: &std::path::Path) -> Vec<git2::Oid> {
    let repo = git2::Repository::open(root).unwrap();
    let mut walk = repo.revwalk().unwrap();
    if walk.push_head().is_err() {
        return Vec::new();
    }
    walk.map(|id| id.unwrap()).collect()
}

pub fn commit_count(root: &std::path::Path) -> usize {
    commits_from_head(root).len()
}

/// Every text `path` ever had in history, newest first.
pub fn git_history(root: &std::path::Path, path: &str) -> Vec<String> {
    let repo = git2::Repository::open(root).unwrap();
    let mut texts: Vec<String> = Vec::new();
    for id in commits_from_head(root) {
        let tree = repo.find_commit(id).unwrap().tree().unwrap();
        let Ok(entry) = tree.get_path(std::path::Path::new(path)) else {
            continue;
        };
        let blob = repo.find_blob(entry.id()).unwrap();
        let text = String::from_utf8_lossy(blob.content()).into_owned();
        if texts.last() != Some(&text) {
            texts.push(text);
        }
    }
    texts
}
