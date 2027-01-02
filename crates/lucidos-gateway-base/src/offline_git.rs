use std::process::Command;

/// Make a git command unable to start a program its repository names.
///
/// The gateway has no git sandbox. An agent can write a repository's config,
/// which names an fsmonitor and a remote that git asks for a missing object.
/// INVARIANT: this covers object, index and worktree-record commands. One that
/// runs hooks, filters, drivers or signature checks still starts programs.
pub fn offline_git() -> std::io::Result<Command> {
    let mut git = lucidos_home::programs::unprivileged("git")?;
    git.args(["-c", "core.fsmonitor=false"]);
    git.env("GIT_NO_LAZY_FETCH", "1");
    // Git before 2.45 ignores that name. An empty list allows no transport.
    git.env("GIT_ALLOW_PROTOCOL", "");
    Ok(git)
}
