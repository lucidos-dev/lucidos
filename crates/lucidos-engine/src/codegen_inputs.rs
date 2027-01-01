pub const APP: &str = "crates/lucidos-app/src/generated";
pub const STYLES: &str = "crates/lucidos-app/src/styles/generated";
pub const SDK: &str = "packages/lucidos-sdk/src/generated";
pub const DOCS: &str = "docs/generated";
pub const INTERNAL: &str = ".codegen";

pub const GENERATED_DIRS: [&str; 5] = [APP, STYLES, SDK, DOCS, INTERNAL];

pub const SOURCE_COMMIT_FILE: &str = "source-commit";

/// The folder in a published frontend that holds the SDK scripts of its commit.
pub const SERVED_SDK_DIR: &str = "sdk";

pub mod command_guard {
    use crate::engine::command_guard as guard;

    pub const BENIGN_PREFIX_WORDS: &[&str] = &guard::BENIGN_PREFIX_WORDS;
    pub const GUARD_SHELLS: &[&str] = &guard::GUARD_SHELLS;
    pub const MAX_SHELL_LAYERS: usize = guard::MAX_SHELL_LAYERS;

    pub fn grants_nothing_heads() -> &'static [&'static str] {
        &guard::GRANTS_NOTHING_HEADS
    }
}

pub fn summary_entry_kinds() -> [&'static str; 9] {
    crate::engine::summary_tree::log::EntryKind::ALL.map(|kind| kind.as_str())
}

pub fn title_match_fixture() -> String {
    crate::engine::title_match::codegen::render_fixture()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceResidentSectionSpec {
    pub id: &'static str,
    pub title: &'static str,
}

pub const VOICE_RESIDENT_SECTIONS: &[VoiceResidentSectionSpec] = &[
    VoiceResidentSectionSpec {
        id: "who-and-where",
        title: "Who you are talking to, and when",
    },
    VoiceResidentSectionSpec {
        id: "this-thread",
        title: "This conversation",
    },
    VoiceResidentSectionSpec {
        id: "workspace-shape",
        title: "What this workspace has",
    },
];
