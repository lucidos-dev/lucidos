//! Pure shared vocabulary constants and validators consumed by `preference_catalog`,
//! `credentials`, `raw_credential_grants`, `agent_sandbox`, and `store/messages`.
//!
//! Tier-2 modules (`response_style`, `fonts`, `themes`, `workspace_fonts`,
//! `backup`, `knowhow`, `oauth`, `event_subscription`, `llm::tools`) re-export
//! these from here so every constant and validator keeps a single definition.

#[cfg(any(test, feature = "test-support"))]
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

pub use lucidos_events::core::data_prefixes::SYSTEM_KNOWHOW_PREFIX;

// ---- Response style ----
pub const RESPONSE_STYLE_STANDARD_ID: &str = "standard";
pub const RESPONSE_STYLE_MAX_ID_CHARS: usize = 40;
pub const RESPONSE_STYLE_MAX_LABEL_CHARS: usize = 40;
pub const RESPONSE_STYLE_MAX_INSTRUCTION_CHARS: usize = 1_000;
pub const RESPONSE_STYLE_MAX_STYLES: usize = 20;

// ---- Fonts & workspace fonts ----
pub const FONT_FOLLOW_THEME: &str = "theme";

pub const BUNDLED_FONT_IDS: [&str; 20] = [
    "system",
    "geist",
    "atkinson-hyperlegible-next",
    "inter",
    "roboto",
    "open-sans",
    "manrope",
    "source-serif-4",
    "lora",
    "literata",
    "fira-code",
    "monospace",
    "geist-mono",
    "atkinson-hyperlegible-mono",
    "jetbrains-mono",
    "ibm-plex-mono",
    "source-code-pro",
    "commit-mono",
    "cascadia-code",
    "vt323",
];

pub const FONT_PREFERENCE_VALUES: [&str; BUNDLED_FONT_IDS.len() + 1] = {
    let mut values = [FONT_FOLLOW_THEME; BUNDLED_FONT_IDS.len() + 1];
    let mut i = 0;
    while i < BUNDLED_FONT_IDS.len() {
        values[i + 1] = BUNDLED_FONT_IDS[i];
        i += 1;
    }
    values
};

pub const WORKSPACE_FONT_ID_PREFIX: &str = "ws-";
pub const WORKSPACE_FONT_MAX_SLUG_LEN: usize = 40;

pub fn validate_workspace_font_slug(slug: &str) -> Result<(), String> {
    let well_formed = !slug.is_empty()
        && slug.len() <= WORKSPACE_FONT_MAX_SLUG_LEN
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--");
    if well_formed {
        Ok(())
    } else {
        Err(format!(
            "'{slug}' is not a font directory name: use up to {WORKSPACE_FONT_MAX_SLUG_LEN} lowercase letters and digits joined by single hyphens"
        ))
    }
}

pub fn workspace_font_slug_of(id: &str) -> Option<&str> {
    id.strip_prefix(WORKSPACE_FONT_ID_PREFIX)
        .filter(|slug| validate_workspace_font_slug(slug).is_ok())
}

pub fn is_workspace_font_id(id: &str) -> bool {
    workspace_font_slug_of(id).is_some()
}

// ---- Themes ----
pub const DEFAULT_THEME_ID: &str = "lucidos";
pub const THEME_MODE_VALUES: [&str; 3] = ["light", "dark", "system"];
pub const THEME_MAX_ID_LENGTH: usize = 64;

static THEME_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]+(-[a-z0-9]+)*$").expect("static regex"));

pub fn is_well_formed_theme_id(id: &str) -> bool {
    id.len() <= THEME_MAX_ID_LENGTH && THEME_ID_RE.is_match(id)
}

pub fn validate_theme_id(id: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if THEME_MODE_VALUES.contains(&id) {
        return Err(format!(
            "'{id}' is a theme mode, not a theme id. Set the '{}' preference for light or dark",
            crate::core::prefs::THEME_MODE.key()
        )
        .into());
    }
    if !is_well_formed_theme_id(id) {
        return Err(format!(
            "theme id '{id}' must be lowercase letters and digits joined by single hyphens"
        )
        .into());
    }
    Ok(())
}

// ---- Backup ----
pub const BACKUP_PROVIDER_IDS: &[&str] = &["google_drive", "dropbox"];

// ---- Tool timeouts ----
pub const TOOL_MAX_TIMEOUT_SECS: u64 = 300;

// ---- OAuth env var naming ----
pub fn oauth_account_env_names(provider: &str) -> [String; 2] {
    let prefix = format!("OAUTH_{}", crate::core::env_var_segment(provider));
    [format!("{prefix}_ACCESS_TOKEN"), format!("{prefix}_EMAIL")]
}

// ---- Knowhow miss sentinels & doc-family helper ----
/// INVARIANT: Format the "knowhow not found" message that the `load_knowhow` LLM tool
/// surfaces to the model when an id doesn't resolve. Centralized so any
/// future callers stay byte-identical with the LLM tool's miss path.
pub fn knowhow_not_found_body(id: &str) -> String {
    if id.starts_with(SYSTEM_KNOWHOW_PREFIX) {
        format!(
            "System knowhow '{}' not found. Check the System Knowhow list in the system prompt for available IDs.",
            id
        )
    } else {
        format!(
            "Know-how '{}' not found. Use the know-how list in the system prompt to see available IDs.",
            id
        )
    }
}

/// INVARIANT: True iff `body` is one of the not-found sentinels produced by
/// [`knowhow_not_found_body`].
pub fn is_knowhow_not_found_body(body: &str) -> bool {
    (body.starts_with("System knowhow '") || body.starts_with("Know-how '"))
        && body.contains("' not found.")
}

#[cfg(any(test, feature = "test-support"))]
fn collect_md_files_recursive(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    let mut sorted: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    sorted.sort();
    for path in sorted {
        if path.is_dir() {
            files.extend(collect_md_files_recursive(&path));
        } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
            files.push(path);
        }
    }
    files
}

#[cfg(any(test, feature = "test-support"))]
pub fn doc_family_text(repo: &Path, rel: &str) -> String {
    let doc = repo.join(rel);
    let read = |path: &Path| {
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    };
    let mut text = read(&doc);
    let folder = doc.with_extension("");
    if folder.is_dir() {
        let mut parts = collect_md_files_recursive(&folder);
        parts.sort();
        for part in parts {
            text.push('\n');
            text.push_str(&read(&part));
        }
    }
    text
}

// ---- String distance ----
pub fn levenshtein(a: &str, b: &str) -> usize {
    let b_chars: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut cur = vec![0usize; b_chars.len() + 1];
    for (i, ca) in a.chars().enumerate() {
        cur[0] = i + 1;
        for (j, &cb) in b_chars.iter().enumerate() {
            let substitution = prev[j] + usize::from(ca != cb);
            cur[j + 1] = substitution.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b_chars.len()]
}
