use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use lucidos_engine::log_legacy;
use lucidos_engine::runtime::{AgentRegistry, CodingAgentDriver};
use lucidos_engine_boot::codegen::{render_all_from_registry, write_all};

fn build_codegen_registry() -> AgentRegistry {
    let drivers: Vec<Arc<dyn CodingAgentDriver>> = vec![
        Arc::new(lucidos_agent_claude_code::ClaudeCodeDriver::new()),
        Arc::new(lucidos_agent_codex::CodexDriver::new()),
        Arc::new(lucidos_agent_pi::PiDriver::new()),
        Arc::new(lucidos_agent_copilot::CopilotDriver::new()),
    ];
    let default_id = drivers[0].id().clone();
    AgentRegistry::new(drivers, default_id).expect("built-in agent drivers form a valid registry")
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (mut out, mut repo_root) = (None, None);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = args.next().map(PathBuf::from),
            "--repo-root" => repo_root = args.next().map(PathBuf::from),
            other => {
                log_legacy!("[Codegen] unknown argument {other}");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(out), Some(repo_root)) = (out, repo_root) else {
        log_legacy!("[Codegen] usage: lucidos-codegen --out <dir> --repo-root <dir>");
        return ExitCode::from(2);
    };
    let registry = build_codegen_registry();
    match write_all(&render_all_from_registry(&repo_root, &registry), &out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log_legacy!("[Codegen] cannot write under {}: {e}", out.display());
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    #[ignore]
    fn write_generated_outputs() {
        let out = std::env::var_os("LUCIDOS_CODEGEN_OUT")
            .expect("LUCIDOS_CODEGEN_OUT names the folder to write into");
        let root =
            std::env::var_os("LUCIDOS_CODEGEN_REPO_ROOT").map_or_else(repo_root, PathBuf::from);
        let registry = build_codegen_registry();
        write_all(&render_all_from_registry(&root, &registry), Path::new(&out))
            .expect("the outputs write");
    }

    #[test]
    fn codegen_registry_renders_all_agent_catalog_entries_and_prefs() {
        let registry = build_codegen_registry();
        let files = render_all_from_registry(&repo_root(), &registry);
        let agent_catalog = files
            .iter()
            .find(|f| f.path.ends_with("agent-catalog.ts"))
            .expect("agent-catalog.ts rendered");
        for id in registry.registered_id_strs() {
            assert!(
                agent_catalog.contents.contains(&format!("\"{id}\"")),
                "agent-catalog.ts missing registered agent {id}"
            );
        }
        let pref_catalog = files
            .iter()
            .find(|f| f.path.ends_with("preference-catalog.ts"))
            .expect("preference-catalog.ts rendered");
        for spec in registry.pref_specs() {
            assert!(
                pref_catalog.contents.contains(&format!("\"{}\"", spec.key)),
                "preference-catalog.ts missing agent pref {}",
                spec.key
            );
        }
    }

    mod guard_tests {
        use super::*;

        /// Drift guard: every agent-contributed preference stays documented in
        /// `system-knowhow/preferences.md` with its catalog default.
        #[test]
        fn doc_lists_every_agent_pref_with_its_catalog_default() {
            let registry = build_codegen_registry();
            lucidos_engine::core::preference_catalog::verify_specs_documented_in_preferences_md(
                &repo_root(),
                &registry.pref_specs(),
            );
        }
    }
}
