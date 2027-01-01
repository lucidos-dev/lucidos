use std::path::Path;

pub use lucidos_agent_runtime::runtime::lucidos_cli::*;

/// INVARIANT: Give a CC session the lucidos-cli skill. Who owns the file decides how.
///
/// - **Lucidos source repo:** the branch's tracked copy owns it, and `main`
///   edits it. The engine never writes or hides it. An engine built from
///   another commit would otherwise block every merge of `main` that changes it.
/// - **App and external repos:** the engine owns it and writes `engine_copy`,
///   then hides a tracked stale copy (`hide_phantom_tracked_skill`).
pub async fn place_lucidos_cli_skill(
    workspace: &Path,
    cwd: &Path,
    kind: crate::engine::thread_events::CodingAgentKind,
    engine_copy: &str,
) {
    use crate::engine::git_ops::hide_phantom_tracked_skill;
    use crate::engine::thread_events::CodingAgentKind;

    match kind {
        CodingAgentKind::Lucidos => {}
        CodingAgentKind::App | CodingAgentKind::External => {
            if let Err(e) = write_lucidos_cli_skill(workspace, cwd, engine_copy) {
                crate::log_legacy!(
                    "[LucidosCLI] failed to install lucidos-cli skill into {}: {}",
                    cwd.display(),
                    e
                );
            }
            hide_phantom_tracked_skill(cwd, LUCIDOS_CLI_SKILL_REL_PATH).await;
        }
    }
}
