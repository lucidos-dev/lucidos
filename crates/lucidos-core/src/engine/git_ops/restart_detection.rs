use std::path::Path;

pub fn is_external_repo_path(repo_path: &Path, dev_root: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(repo_path) != canon(dev_root)
}

#[path = "../../../../engine_crate_paths.rs"]
mod engine_crate_paths;

const FRONT_DOOR_CRATES: &[&str] = &["lucidos-gateway", "lucidos-cli"];

/// The gateway builds in every `lucidos-gateway-*` crate, the same prefix its
/// build ID and architecture scans read. A crate split off the gateway thus
/// needs no new entry here.
const GATEWAY_CRATE_PREFIX: &str = "lucidos-gateway-";

fn is_front_door_crate(name: &str) -> bool {
    FRONT_DOOR_CRATES.contains(&name) || name.starts_with(GATEWAY_CRATE_PREFIX)
}

/// INVARIANT: Files outside the binary crates that a binary `include_str!`s or
/// `include_bytes!`s. A running process serves the copy it was BUILT with, so
/// only a rebuild picks up an edit. Some read as docs or frontend files by
/// path: the changelog, the CLI skill, the stylesheet served to app iframes.
/// `a_file_a_binary_embeds_requires_a_restart` fails when one is missing here.
const EMBEDDED_FILES: &[&str] = &[
    "RELEASE",
    "CHANGELOG.md",
    "release-notices.toml",
    "system-knowhow/git-hosts.json",
    ".agents/skills/lucidos-cli/SKILL.md",
    "crates/lucidos-app/VERSION",
    "crates/lucidos-app/index.html",
    "crates/lucidos-app/public/favicon.svg",
    "crates/lucidos-app/public/outbox-handoff.js",
    "crates/lucidos-app/public/remote-client-upgrade.js",
    "crates/lucidos-app/src/styles/global/shared-components.css",
    "crates/lucidos-app/src/styles/global/surface.css",
    "crates/lucidos-app/src/styles/global/text-input.css",
];

/// Host modules bundled into the SDK served by the engine. The real esbuild
/// input graph is checked against this inventory in sdkSharedComponentBoundary.test.ts.
const SDK_HOST_BUNDLE_INPUTS: &[&str] = &[
    "crates/lucidos-app/src/components/shared/ControlOptionList.tsx",
    "crates/lucidos-app/src/components/shared/ModelSelectionPicker.tsx",
    "crates/lucidos-app/src/components/shared/SearchField.tsx",
    "crates/lucidos-app/src/components/shared/SearchIcon.tsx",
    "crates/lucidos-app/src/components/shared/dropdownPresentation.tsx",
    "crates/lucidos-app/src/components/shared/typeahead.ts",
    "crates/lucidos-app/src/components/shared/useListFilter.ts",
    "crates/lucidos-app/src/hooks/anchorGap.ts",
    "crates/lucidos-app/src/hooks/panelStepMorph.ts",
    "crates/lucidos-app/src/hooks/useAnchoredPopover.ts",
    "crates/lucidos-app/src/hooks/useEscapeStep.ts",
    "crates/lucidos-app/src/hooks/useFocusWhenPlaced.ts",
    "crates/lucidos-app/src/hooks/useModelSelection.ts",
    "crates/lucidos-app/src/store/modelProviders.ts",
    "crates/lucidos-app/src/store/modelSelection.ts",
    "crates/lucidos-app/src/store/overlayStack.ts",
    "crates/lucidos-app/src/store/reasoningLevels.ts",
    "crates/lucidos-app/src/store/workspaceRun.ts",
    "crates/lucidos-app/src/store/workspaceState.ts",
    "crates/lucidos-app/src/utils/abortSignals.ts",
    "crates/lucidos-app/src/utils/disclosureMotion.ts",
    "crates/lucidos-app/src/utils/dom.ts",
    "crates/lucidos-app/src/utils/layoutMedia.ts",
    "crates/lucidos-app/src/utils/listFilter.ts",
    "crates/lucidos-app/src/utils/pointerPress.ts",
    "crates/lucidos-app/src/utils/tapGesture.ts",
];

const APP_COMPILE_INPUTS: &[&str] = &[
    "crates/lucidos-app/tauri.conf.json",
    "crates/lucidos-app/Info.plist",
    "crates/lucidos-app/capabilities/",
    "crates/lucidos-app/permissions/",
    "crates/lucidos-app/icons/",
];

pub fn files_require_restart(files: &[String]) -> bool {
    files.iter().any(|f| {
        let is_rust_source = f.ends_with(".rs")
            || f == "Cargo.toml"
            || f.ends_with("/Cargo.toml")
            || f == "Cargo.lock";
        let is_test_or_doc = f.contains("/tests/") || f.starts_with("tests/") || f.ends_with(".md");
        let is_migration =
            f.ends_with(".sql") && (f.contains("/migrations/") || f.starts_with("migrations/"));
        // INVARIANT: packages/lucidos-sdk → /api/v1/sdk.js. The bundle is rebuilt by
        // `web-dev.sh -b` on engine restart; without restart the previously-
        // built dist/sdk.js keeps being served.
        let is_sdk_bundle_source = (f.starts_with("packages/lucidos-sdk/") && !is_test_or_doc)
            || SDK_HOST_BUNDLE_INPUTS.contains(&f.as_str());
        let crate_name = f
            .strip_prefix("crates/")
            .and_then(|path| path.split_once('/'))
            .map(|(name, _)| name);
        let in_binary_crate = !is_test_or_doc
            && crate_name.is_some_and(|name| {
                is_front_door_crate(name)
                    || engine_crate_paths::engine_crates().any(|engine_crate| engine_crate == name)
            });
        // INVARIANT: The host's @font-face resolves the vendored fonts through Vite, and
        // `core::fonts` embeds the same files to serve app iframes.
        let is_vendored_font =
            f.starts_with("crates/lucidos-app/src/assets/fonts/") && f.ends_with(".woff2");
        let is_app_compile_input = APP_COMPILE_INPUTS.iter().any(|i| f.starts_with(i));
        (is_rust_source && !is_test_or_doc)
            || is_migration
            || is_app_compile_input
            || is_sdk_bundle_source
            || in_binary_crate
            || is_vendored_font
            || EMBEDDED_FILES.contains(&f.as_str())
            || engine_crate_paths::ENGINE_INVENTORY_INPUTS.contains(&f.as_str())
    })
}

const APP_IFRAME_BUNDLED_EXTENSIONS: &[&str] = &[
    "html", "htm", "css", "js", "svg", "png", "jpg", "jpeg", "gif", "webp", "ico", "woff", "woff2",
    "ttf", "otf", "json",
];

pub fn any_iframe_bundled_file_changed(files: &[String], app_id: &str) -> bool {
    let prefix = format!("data/apps/{}/", app_id);
    files.iter().any(|f| {
        if !f.starts_with(&prefix) {
            return false;
        }
        // INVARIANT: index.html and manifest.json are always iframe-bundled even if a
        // future ext-list edit forgets them.
        if f == &format!("{prefix}index.html") || f == &format!("{prefix}manifest.json") {
            return true;
        }
        let ext = std::path::Path::new(f)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        match ext {
            Some(e) => APP_IFRAME_BUNDLED_EXTENSIONS.contains(&e.as_str()),
            None => false,
        }
    })
}

pub use crate::core::git::files_have_client_update;
#[cfg(any(test, feature = "test-support"))]
pub use crate::core::git::{CLIENT_BUNDLE_DIRS, CLIENT_BUNDLE_FILES};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_bundle_host_inputs_require_rebuild_but_host_adapters_do_not() {
        for input in SDK_HOST_BUNDLE_INPUTS {
            assert!(files_require_restart(&[(*input).into()]), "{input}");
        }
        assert!(!files_require_restart(&[
            "crates/lucidos-app/src/components/shared/Disclosure.tsx".into()
        ]));
    }

    #[test]
    fn configured_engine_crates_include_embedded_assets() {
        for name in engine_crate_paths::engine_crates() {
            assert!(files_require_restart(&[format!(
                "crates/{name}/src/embedded.css"
            )]));
            assert!(!files_require_restart(&[format!(
                "crates/{name}/tests/fixture.css"
            )]));
        }
        assert!(files_require_restart(&[
            engine_crate_paths::TIER_MAP_PATH.into()
        ]));
    }
}
