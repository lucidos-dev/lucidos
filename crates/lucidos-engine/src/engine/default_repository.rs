use std::path::Path;

use crate::core::repositories::Repository;
use lucidos_core::ports::git::DEFAULT_REPO_NAME;

/// INVARIANT: The repository a coding agent gets when nobody names one. It never refuses:
/// a second repository called "lucidos" must not stop every default session.
pub async fn default_repository(repos: &[Repository]) -> Option<&Repository> {
    let checkout = if crate::paths::has_lucidos_source() {
        std::fs::canonicalize(super::git_ops::main_worktree().await).ok()
    } else {
        None
    };
    pick(repos, checkout.as_deref())
}

fn pick<'a>(repos: &'a [Repository], checkout: Option<&Path>) -> Option<&'a Repository> {
    let oldest = |fits: &dyn Fn(&Repository) -> bool| {
        repos
            .iter()
            .filter(|r| fits(r))
            .min_by_key(|r| (r.created_at, r.id))
    };
    let folded = DEFAULT_REPO_NAME.to_lowercase();
    checkout
        .and_then(|checkout| {
            oldest(&|r| std::fs::canonicalize(&r.path).is_ok_and(|path| path == checkout))
        })
        .or_else(|| oldest(&|r| r.name == DEFAULT_REPO_NAME))
        .or_else(|| oldest(&|r| r.name.to_lowercase() == folded))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str, path: &Path, age_days: i64) -> Repository {
        Repository {
            id: uuid::Uuid::new_v4(),
            name: name.into(),
            path: path.to_string_lossy().into_owned(),
            description: None,
            root_commit_sha: None,
            created_at: chrono::Utc::now() - chrono::Duration::days(age_days),
        }
    }

    #[test]
    fn the_checkout_wins_then_the_exact_name_then_any_case_and_the_oldest_breaks_a_tie() {
        let source = tempfile::tempdir().unwrap();
        let gone = Path::new("/nonexistent/repository");
        let checkout = std::fs::canonicalize(source.path()).unwrap();
        let link = source.path().with_extension("link");
        std::os::unix::fs::symlink(source.path(), &link).unwrap();

        let folded = repo("lucidos", gone, 9);
        let newer = repo(DEFAULT_REPO_NAME, gone, 1);
        let older = repo(DEFAULT_REPO_NAME, gone, 5);
        let renamed = repo("my-fork", &link, 0);
        let other = repo("example-repo", gone, 20);
        let all = [
            other.clone(),
            folded.clone(),
            newer.clone(),
            older.clone(),
            renamed.clone(),
        ];
        let picked = |repos: &[Repository], checkout| pick(repos, checkout).map(|r| r.id);

        assert_eq!(picked(&all, Some(&checkout)), Some(renamed.id));
        assert_eq!(
            picked(&all, None),
            Some(older.id),
            "an install without source"
        );
        assert_eq!(picked(&all[..4], Some(&checkout)), Some(older.id));
        assert_eq!(picked(&all[..2], Some(&checkout)), Some(folded.id));
        assert_eq!(picked(&all[..1], Some(&checkout)), None);
        std::fs::remove_file(&link).unwrap();
    }
}
