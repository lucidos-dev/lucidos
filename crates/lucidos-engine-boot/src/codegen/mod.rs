mod app_reach;

use std::path::Path;

mod agent_catalog;
mod agent_surface;
mod engine_constants;
mod gateway_constants;
mod knowhow_blocks;
mod permission_notes;

#[cfg(test)]
use lucidos_engine::codegen_inputs::GENERATED_DIRS;
use lucidos_engine::codegen_inputs::{APP, DOCS, INTERNAL, SDK, STYLES};
pub(crate) use lucidos_engine::core::codegen::quoted;
pub use lucidos_engine::core::codegen::REGENERATE;

pub struct GeneratedFile {
    pub path: String,
    pub contents: String,
}

fn file(dir: &str, name: &str, contents: String) -> GeneratedFile {
    GeneratedFile {
        path: format!("{dir}/{name}"),
        contents,
    }
}

pub fn render_all_from_registry(
    repo_root: &Path,
    registry: &lucidos_engine::runtime::AgentRegistry,
) -> Vec<GeneratedFile> {
    let agents = registry.catalog_entries();
    let agent_pref_specs = registry.pref_specs();
    render_all_with_agents(repo_root, &agents, &agent_pref_specs)
}

pub fn render_all_with_agents(
    repo_root: &Path,
    agents: &[lucidos_core::runtime::AgentCatalogEntry],
    agent_pref_specs: &[&'static lucidos_engine::core::preference_catalog::PrefSpec],
) -> Vec<GeneratedFile> {
    use lucidos_engine::core::{
        fonts, preference_catalog, store::messages::spoken_merge, themes::parts,
    };
    use lucidos_engine::engine::thread_lifecycle;
    let agent_ids: Vec<&str> = agents.iter().map(|entry| entry.id.as_str()).collect();
    vec![
        file(
            INTERNAL,
            "knowhow-blocks.json",
            knowhow_blocks::render(repo_root),
        ),
        file(DOCS, "agent-surface.json", agent_surface::render()),
        GeneratedFile {
            path: lucidos_wire_codegen::WIRE_FILE.to_string(),
            contents: lucidos_wire_codegen::render(repo_root),
        },
        file(
            APP,
            "thread-lifecycle.ts",
            thread_lifecycle::codegen::render_ts(),
        ),
        file(
            APP,
            "cross-validation-fixture.json",
            thread_lifecycle::codegen::render_fixture(),
        ),
        file(
            APP,
            "spoken-merge-fixture.json",
            spoken_merge::render_fixture(),
        ),
        file(
            APP,
            "title-match-fixture.json",
            lucidos_engine::codegen_inputs::title_match_fixture(),
        ),
        file(APP, "gateway-constants.ts", gateway_constants::render()),
        file(APP, "permission-notes.ts", permission_notes::render()),
        file(
            APP,
            "version-order-fixture.json",
            serde_json::to_string_pretty(lucidos_update_channel::ORDERED_VERSIONS)
                .expect("the version fixture serialises"),
        ),
        file(STYLES, "font-faces.css", fonts::codegen::render_css()),
        file(
            STYLES,
            "theme-parts.css",
            parts::codegen::render_shell_css(),
        ),
        file(
            STYLES,
            "theme-parts-frame.css",
            parts::codegen::render_frame_css(),
        ),
        file(SDK, "agent-catalog.ts", agent_catalog::render(agents)),
        file(SDK, "app-reach.ts", app_reach::render()),
        file(
            SDK,
            "capabilities.ts",
            lucidos_capabilities::codegen::render_sdk_capabilities(REGENERATE),
        ),
        file(SDK, "engine-constants.ts", engine_constants::render()),
        file(SDK, "font-catalog.ts", fonts::codegen::render_ts()),
        file(
            SDK,
            "navigate-targets.ts",
            lucidos_engine::llm::tools::misc::navigate_targets_codegen::render_with_agents(
                &agent_ids,
            ),
        ),
        file(
            SDK,
            "preference-catalog.ts",
            preference_catalog::codegen::render_with_agents(agent_pref_specs, &agent_ids),
        ),
        file(SDK, "theme-parts.ts", parts::codegen::render_ts()),
    ]
}

pub fn write_all(files: &[GeneratedFile], out_dir: &Path) -> std::io::Result<()> {
    for f in files {
        let path = out_dir.join(&f.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, &f.contents)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_engine::runtime::CodingAgentDriver;
    use std::collections::BTreeSet;
    use std::sync::Arc;

    fn stub_registry() -> lucidos_engine::runtime::AgentRegistry {
        let driver = Arc::new(lucidos_engine::runtime::agent_driver::StubAgentDriver::new(
            "stub-agent",
        ));
        let default_id = driver.id().clone();
        lucidos_engine::runtime::AgentRegistry::new(vec![driver], default_id)
            .expect("stub registry is valid")
    }

    mod guard_tests {
        use super::*;

        pub(super) fn repo_root() -> std::path::PathBuf {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
        }

        #[test]
        fn every_generated_file_renders_once_into_a_generated_folder() {
            let files = render_all_from_registry(&repo_root(), &stub_registry());
            let mut seen = BTreeSet::new();
            for f in &files {
                assert!(seen.insert(&f.path), "{} is rendered twice", f.path);
                assert!(
                    GENERATED_DIRS
                        .iter()
                        .any(|dir| f.path.strip_prefix(dir).is_some_and(|n| n.starts_with('/'))),
                    "{} is outside the generated folders",
                    f.path
                );
                assert!(
                    f.contents.contains(REGENERATE) || f.path.ends_with(".json"),
                    "{} does not name {REGENERATE} in its header",
                    f.path
                );
            }
        }

        #[test]
        fn all_persisted_event_types_matches_the_enum() {
            let parsed = lucidos_wire_codegen::persisted_event_type_names(&repo_root());
            let listed: BTreeSet<String> =
                lucidos_engine::engine::thread_lifecycle::all_persisted_event_types()
                    .into_iter()
                    .map(str::to_string)
                    .collect();
            let missing: Vec<&String> = parsed.difference(&listed).collect();
            let extra: Vec<&String> = listed.difference(&parsed).collect();
            assert!(
                missing.is_empty(),
                "these persisted `ThreadEvent` variants are missing from \
             `all_persisted_event_types()`, so they never reach EVENT_CLASSIFICATION \
             or the frontend's drift guard: {missing:?}"
            );
            assert!(
                extra.is_empty(),
                "`all_persisted_event_types()` names events the enum does not have \
             (or names a transient one): {extra:?}"
            );
        }

        #[test]
        fn spend_cap_notice_reset_is_null_in_serde_and_in_the_wire_type() {
            let notice = lucidos_engine::llm::spend_cap::SpendCapNotice {
                provider: lucidos_engine::llm::spend_cap::SpendCapSource::Model(
                    lucidos_engine::llm::ProviderKind::OpenAi,
                ),
                resets_at: None,
                message: "spent".into(),
            };
            let wire = serde_json::to_value(notice).unwrap();
            assert_eq!(wire.get("resets_at"), Some(&serde_json::Value::Null));
            assert!(
                lucidos_wire_codegen::render(&repo_root()).contains("  resets_at: string | null;")
            );
        }

        #[test]
        fn the_wire_file_is_in_the_app_generated_folder() {
            assert!(lucidos_wire_codegen::WIRE_FILE
                .strip_prefix(APP)
                .is_some_and(|name| name.starts_with('/')));
        }

        #[test]
        fn codegen_sentinel_is_rendered() {
            let script = std::fs::read_to_string(repo_root().join("scripts/lib/codegen.sh"))
                .expect("scripts/lib/codegen.sh exists");
            let sentinel = script
                .lines()
                .find_map(|l| l.strip_prefix("CODEGEN_SENTINEL="))
                .expect("codegen.sh names a sentinel");
            assert!(
                render_all_from_registry(&repo_root(), &stub_registry())
                    .iter()
                    .any(|f| f.path == sentinel),
                "CODEGEN_SENTINEL={sentinel} is not a file render_all_from_registry writes"
            );
        }
    }
}
