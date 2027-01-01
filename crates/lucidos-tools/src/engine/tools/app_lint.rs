use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::ops::Range;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::LazyLock;

use crate::core::contained_path::pin_data_contained;
use crate::core::data_access::check_data_read;
use regex::Regex;
use rustix::fs::{self, Dir, FileType, Mode, OFlags};

const MAX_LISTED_FINDINGS: usize = 10;
const MAX_LINT_FILE_BYTES: usize = 1024 * 1024;
const MAX_LINT_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_LINT_FILES: usize = 128;
const MAX_LINT_PAGES: usize = 64;
const MAX_LINT_DIRS: usize = 128;
const MAX_LINT_ENTRIES: usize = 4096;
const THEME_PATH: &str = "/api/v1/sdk-iframe.css";
const THEME_API_SUFFIX: &str = "sdk-iframe.css";
const LUCIDOS_BUTTON_CLASSES: [&str; 14] = [
    "action-btn",
    "icon-btn",
    "segmented-btn",
    "pill-bar-btn",
    "toggle-switch",
    "accent-link",
    "list-row-add-card",
    "dropdown-trigger",
    "dropdown-option",
    "control-item",
    "disclosure-trigger",
    "search-field-clear",
    "surface-back",
    "surface-close",
];
const OTHER_INTERACTIVE_CLASSES: &[&str] = &[
    "lucidos-select",
    "text-input",
    "search-field",
    "search-field-input",
    "toggle-slider",
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum AppLintRule {
    UngatedHover,
    ActionBtnAsState,
    VariantWithoutBase { variant: String },
    BareNativeSelect,
    BareNativeButton,
    SharedComponentOverride { properties: String },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct AppLintFinding {
    pub path: String,
    pub line: usize,
    pub rule: AppLintRule,
}

impl AppLintFinding {
    fn message(&self) -> String {
        let line = self.line;
        match &self.rule {
            AppLintRule::UngatedHover => format!(
                "line {line}: a `:hover` rule outside `@media (hover: hover)` stays on after a \
                 tap on a touch screen, so move it inside `@media (hover: hover) {{ … }}`."
            ),
            AppLintRule::ActionBtnAsState => format!(
                "line {line}: swapping `action-btn` variants shows the current choice as a button \
                 to press, so use `.segmented-btn.active` for one-of-N or `.pill-bar-btn` with \
                 `aria-pressed` for a filter."
            ),
            AppLintRule::VariantWithoutBase { variant } => format!(
                "line {line}: `{variant}` without the base `action-btn` draws a plain browser \
                 button, so write `class=\"action-btn {variant}\"`."
            ),
            AppLintRule::BareNativeSelect => format!(
                "line {line}: use `lucidos.ui.Select` or enhance `select.lucidos-select` instead \
                 of a bare single-choice `<select>`."
            ),
            AppLintRule::BareNativeButton => format!(
                "line {line}: give this `<button>` a Lucidos control class, such as \
                 `action-btn action-btn-secondary` for a neutral action."
            ),
            AppLintRule::SharedComponentOverride { properties } => format!(
                "line {line}: `{properties}` overrides a Lucidos control's chrome or sizing. \
                 Use the control as shipped and put layout or spacing on a wrapper."
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Html,
    Css,
    Js,
}

fn app_file_kind(data_path: &str) -> Option<FileKind> {
    let (id, file) = data_path.strip_prefix("apps/")?.split_once('/')?;
    if [id]
        .into_iter()
        .chain(file.split('/'))
        .any(|part| part.is_empty() || matches!(part, "." | "..") || part.contains('\\'))
    {
        return None;
    }
    let ext = file.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => Some(FileKind::Html),
        "css" => Some(FileKind::Css),
        "js" | "mjs" => Some(FileKind::Js),
        _ => None,
    }
}

pub(crate) fn app_lint_note(
    data_path: &str,
    content: &str,
    data_dir: Option<&Path>,
) -> Option<String> {
    app_file_kind(data_path)?;
    match data_dir.map(|dir| AppDisk::new(dir, data_path)).transpose() {
        Ok(disk) => app_lint_note_with_disk(data_path, content, disk.as_ref()),
        Err(error) => {
            let mut note = app_lint_note_with_disk(data_path, content, None).unwrap_or_default();
            note.push_str(&format!(
                "\n\n[APP LINT] {data_path}: could not inspect related app assets: {error}"
            ));
            Some(note)
        }
    }
}

fn app_lint_note_with_disk(
    data_path: &str,
    content: &str,
    disk: Option<&AppDisk>,
) -> Option<String> {
    let findings = lint_app_file(data_path, content, disk);
    if findings.is_empty() {
        return None;
    }
    let mut note = format!(
        "\n\n[APP LINT] {data_path}: {} problem(s). The file is saved; fix them now:",
        findings.len()
    );
    for finding in findings.iter().take(MAX_LISTED_FINDINGS) {
        note.push_str("\n  ");
        if finding.path != data_path {
            note.push_str(&finding.path);
            note.push_str(": ");
        }
        note.push_str(&finding.message());
    }
    if findings.len() > MAX_LISTED_FINDINGS {
        note.push_str(&format!(
            "\n  …and {} more of the same kinds.",
            findings.len() - MAX_LISTED_FINDINGS
        ));
    }
    Some(note)
}

pub(crate) fn app_lint_note_on_disk(data_dir: &Path, data_path: &str) -> Option<String> {
    app_file_kind(data_path)?;
    let disk = match AppDisk::new(data_dir, data_path) {
        Ok(disk) => disk,
        Err(e) => {
            return Some(format!(
                "\n\n[APP LINT] {data_path}: could not read the file back to lint it: {e}"
            ));
        }
    };
    match disk.read(data_path, MAX_LINT_FILE_BYTES) {
        Ok(content) => app_lint_note_with_disk(data_path, &content, Some(&disk)),
        Err(e) => Some(format!(
            "\n\n[APP LINT] {data_path}: could not read the file back to lint it: {e}"
        )),
    }
}

struct LintBudget {
    remaining_files: usize,
    remaining_bytes: usize,
}

impl Default for LintBudget {
    fn default() -> Self {
        Self {
            remaining_files: MAX_LINT_FILES,
            remaining_bytes: MAX_LINT_TOTAL_BYTES,
        }
    }
}

fn lint_app_file(data_path: &str, content: &str, disk: Option<&AppDisk>) -> Vec<AppLintFinding> {
    let Some(kind) = app_file_kind(data_path) else {
        return Vec::new();
    };
    let pages = if kind == FileKind::Html {
        vec![data_path.to_owned()]
    } else {
        disk.map_or_else(Vec::new, AppDisk::pages)
    };
    let written = Source::new(data_path.to_owned(), kind, content);
    let mut sources = HashMap::from([(data_path.to_owned(), Some(written))]);
    let mut budget = LintBudget::default();
    let mut legacy = HashSet::from([data_path.to_owned()]);
    let mut findings = Vec::new();
    for page in pages {
        let (themed, loaded) = page_assets(&page, disk, &mut sources, &mut budget);
        if !themed || !loaded.contains(data_path) {
            continue;
        }
        let controls = sources[&page]
            .as_ref()
            .expect("loaded page")
            .lint_controls(&mut findings);
        for path in loaded {
            let source = sources[&path].as_ref().expect("loaded asset");
            source.lint_overrides(&controls, &mut findings);
            legacy.insert(path);
        }
    }
    for path in legacy {
        sources[&path]
            .as_ref()
            .expect("loaded source")
            .lint_legacy(&mut findings);
    }
    findings.sort_by(|a, b| (a.path != data_path, a).cmp(&(b.path != data_path, b)));
    findings.dedup();
    findings
}

// This graph is per HTML page, not per app. A shared asset can be themed on
// one page and unthemed on another. The written content overlays disk state.
fn page_assets(
    page: &str,
    disk: Option<&AppDisk>,
    sources: &mut HashMap<String, Option<Source>>,
    budget: &mut LintBudget,
) -> (bool, HashSet<String>) {
    let app = page["apps/".len()..]
        .find('/')
        .map_or(page, |end| &page[.."apps/".len() + end]);
    let mut themed = false;
    let mut loaded = HashSet::new();
    let mut pending = vec![page.to_owned()];
    while let Some(path) = pending.pop() {
        if loaded.contains(&path) {
            continue;
        }
        let source = sources.entry(path.clone()).or_insert_with(|| {
            if budget.remaining_files == 0 || budget.remaining_bytes == 0 {
                return None;
            }
            let kind = app_file_kind(&path)?;
            let max_bytes = MAX_LINT_FILE_BYTES.min(budget.remaining_bytes);
            budget.remaining_files -= 1;
            let content = match disk?.read(&path, max_bytes) {
                Ok(content) => content,
                Err(error) => {
                    if error.kind() == std::io::ErrorKind::InvalidData {
                        budget.remaining_bytes -= max_bytes;
                    }
                    return None;
                }
            };
            budget.remaining_bytes = budget.remaining_bytes.saturating_sub(content.len());
            Some(Source::new(path.clone(), kind, &content))
        });
        let Some(source) = source else { continue };
        for reference in source.references() {
            let url = reference
                .url
                .trim()
                .split(['?', '#'])
                .next()
                .unwrap_or_default();
            if reference.kind == FileKind::Css && url == THEME_PATH {
                themed = true;
                continue;
            }
            if let Some(asset) = resolve_asset(app, reference.base.unwrap_or(page), url)
                .filter(|asset| app_file_kind(asset) == Some(reference.kind))
            {
                pending.push(asset);
            }
        }
        loaded.insert(path);
    }
    (themed, loaded)
}

fn resolve_asset(app: &str, base: &str, url: &str) -> Option<String> {
    if url.is_empty() || url.contains([':', '\\']) {
        return None;
    }
    let (base_dir, relative) = if url.starts_with('/') {
        let id = app.strip_prefix("apps/")?;
        let relative = url
            .strip_prefix("/app/")
            .and_then(|rest| rest.strip_prefix(id))
            .and_then(|rest| rest.strip_prefix('/'))
            .or_else(|| {
                url.strip_prefix("/api/v1/")
                    .and_then(|rest| rest.strip_prefix(app))
                    .and_then(|rest| rest.strip_prefix('/'))
            })?;
        (app, relative)
    } else {
        (base.rsplit_once('/')?.0, url)
    };
    let relative = urlencoding::decode(relative).ok()?;
    let mut parts: Vec<_> = base_dir.split('/').collect();
    for part in relative.split('/') {
        match part {
            "" | "." => continue,
            ".." if parts.len() > 2 => {
                parts.pop();
            }
            ".." => return None,
            part if part.contains(['\\', '\0']) => return None,
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn invalid_app_file() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "not a regular local app file",
    )
}

fn open_child(dir: &OwnedFd, name: &str, flags: OFlags) -> std::io::Result<OwnedFd> {
    if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\', '\0']) {
        return Err(invalid_app_file());
    }
    Ok(fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | flags,
        Mode::empty(),
    )?)
}

struct AppDisk {
    root_fd: OwnedFd,
    app_prefix: String,
}

impl AppDisk {
    fn new(data: &Path, path: &str) -> std::io::Result<Self> {
        let id = path
            .strip_prefix("apps/")
            .and_then(|rest| rest.split_once('/'))
            .map(|(id, _)| id)
            .ok_or_else(invalid_app_file)?;
        let root = pin_data_contained(data, format!("apps/{id}")).ok_or_else(invalid_app_file)?;
        check_data_read(data.parent().unwrap_or(data), &root)?;
        let root_fd = root.open_folder()?;
        Ok(Self {
            root_fd,
            app_prefix: format!("apps/{id}"),
        })
    }

    fn read(&self, path: &str, max_bytes: usize) -> std::io::Result<String> {
        let rel = path
            .strip_prefix(&self.app_prefix)
            .and_then(|rest| rest.strip_prefix('/'))
            .ok_or_else(invalid_app_file)?;
        let mut segments = rel.split('/');
        let name = segments.next_back().ok_or_else(invalid_app_file)?;
        let mut current: Option<OwnedFd> = None;
        for segment in segments {
            current = Some(open_child(
                current.as_ref().unwrap_or(&self.root_fd),
                segment,
                OFlags::DIRECTORY,
            )?);
        }
        let file = std::fs::File::from(open_child(
            current.as_ref().unwrap_or(&self.root_fd),
            name,
            OFlags::NONBLOCK,
        )?);
        if !file.metadata()?.is_file() {
            return Err(invalid_app_file());
        }
        let limit = max_bytes.saturating_add(1);
        let mut buf = Vec::new();
        file.take(limit as u64).read_to_end(&mut buf)?;
        if buf.len() > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "file exceeds lint size limit",
            ));
        }
        String::from_utf8(buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    fn pages(&self) -> Vec<String> {
        let mut paths = Vec::new();
        let mut dirs = vec![(None, self.app_prefix.clone())];
        let mut dirs_queued = 1;
        let mut entries_left = MAX_LINT_ENTRIES;
        'crawl: while let Some((fd, prefix)) = dirs.pop() {
            let fd = fd.as_ref().unwrap_or(&self.root_fd);
            let Ok(dir) = Dir::read_from(fd) else {
                continue;
            };
            for entry in dir.map_while(Result::ok) {
                if entries_left == 0 || paths.len() == MAX_LINT_PAGES {
                    break 'crawl;
                }
                entries_left -= 1;
                let Ok(name) = entry.file_name().to_str() else {
                    continue;
                };
                if matches!(name, "." | "..") {
                    continue;
                }
                let kind = entry.file_type();
                let path = format!("{prefix}/{name}");
                if matches!(kind, FileType::Directory | FileType::Unknown)
                    && dirs_queued < MAX_LINT_DIRS
                {
                    if let Ok(child) = open_child(fd, name, OFlags::DIRECTORY) {
                        dirs_queued += 1;
                        dirs.push((Some(child), path));
                        continue;
                    }
                }
                if matches!(kind, FileType::RegularFile | FileType::Unknown)
                    && app_file_kind(&path) == Some(FileKind::Html)
                {
                    paths.push(path);
                }
            }
        }
        paths.sort();
        paths
    }
}

struct AssetReference<'a> {
    url: &'a str,
    // JS href assignments resolve against the document; imports and src/href
    // markup resolve against the file containing the reference.
    base: Option<&'a str>,
    kind: FileKind,
}

struct Tag<'a> {
    offset: usize,
    name: &'a str,
    attrs: regex::Match<'a>,
}

impl<'a> Tag<'a> {
    fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    fn attribute(&self, name: &str) -> Option<(usize, &'a str)> {
        HTML_ATTR
            .captures_iter(self.attrs.as_str())
            .find_map(|capture| {
                let attr = capture.get(1)?;
                attr.as_str().eq_ignore_ascii_case(name).then(|| {
                    let value = (2..=4)
                        .find_map(|group| capture.get(group))
                        .map_or("", |value| value.as_str());
                    (self.attrs.start() + attr.start(), value)
                })
            })
    }

    fn attr(&self, name: &str) -> Option<&'a str> {
        self.attribute(name).map(|(_, value)| value)
    }

    fn classes(&self) -> &'a str {
        self.attr("class").unwrap_or_default()
    }

    fn event_handlers(&self) -> impl Iterator<Item = (usize, &'a str)> {
        let attrs_start = self.attrs.start();
        HTML_ATTR
            .captures_iter(self.attrs.as_str())
            .filter_map(move |capture| {
                let attr = capture.get(1)?;
                let name = attr.as_str();
                if name.len() <= 2
                    || !name.is_char_boundary(2)
                    || !name[..2].eq_ignore_ascii_case("on")
                {
                    return None;
                }
                let value = (2..=4)
                    .find_map(|group| capture.get(group))
                    .map_or("", |value| value.as_str());
                Some((attrs_start + attr.start(), value))
            })
    }
}

static HTML_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<([a-zA-Z][\w:-]*)((?:\s+(?:[^'\">]|'[^']*'|\"[^\"]*\")*)?)/?>"#).unwrap()
});
static HTML_ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([^\s=/'\"<>]+)(?:\s*=\s*(?:\"([^\"]*)\"|'([^']*)'|([^\s>]+)))?"#).unwrap()
});
static CSS_IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)@import\s+(?:url\(\s*)?(?:\"([^\"]+)\"|'([^']+)'|([^\s);]+))"#).unwrap()
});
static JS_CSS_HREF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?:\.href\s*=\s*|\.setAttribute\(\s*['\"]href['\"]\s*,\s*)((?:(?:window|self|globalThis)\.)?lucidos\.apiUrl\(\s*)?['\"`]([^'\"`]+)['\"`]"#,
    )
    .unwrap()
});
static JS_IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\b(?:import\s*\(\s*|import\s+|(?:import|export)\s+[^;'\"`]+?\sfrom\s*)['\"`]([^'\"`]+)['\"`]"#).unwrap()
});

fn code_captures<'a>(
    pattern: &'a Regex,
    text: &'a str,
    quotes: &'a [u8],
) -> impl Iterator<Item = regex::Captures<'a>> {
    let bytes = text.as_bytes();
    let mut pos = 0;
    pattern.captures_iter(text).filter(move |capture| {
        let start = capture.get(0).unwrap().start();
        while pos < start {
            pos = if quotes.contains(&bytes[pos]) {
                skip_string(bytes, pos, bytes.len())
            } else {
                pos + 1
            };
        }
        pos == start
    })
}

struct Source {
    path: String,
    kind: FileKind,
    text: String,
    css: Vec<Range<usize>>,
    js: Vec<Range<usize>>,
    raw_text: Vec<Range<usize>>,
    newlines: Vec<usize>,
}

impl Source {
    fn new(path: String, kind: FileKind, content: &str) -> Self {
        let mut bytes = content.as_bytes().to_vec();
        let whole = 0..bytes.len();
        let (css, js, raw_text) = match kind {
            FileKind::Css => {
                blank_css_comments(&mut bytes, whole.clone());
                (vec![whole], Vec::new(), Vec::new())
            }
            FileKind::Js => {
                blank_js_comments(&mut bytes, whole.clone());
                (Vec::new(), vec![whole], Vec::new())
            }
            FileKind::Html => {
                blank_html_comments(&mut bytes);
                let markup = String::from_utf8_lossy(&bytes).into_owned();
                let RawElementBodies { css, js, raw_text } = raw_element_bodies(&markup);
                for range in &css {
                    blank_css_comments(&mut bytes, range.clone());
                }
                for range in &js {
                    blank_js_comments(&mut bytes, range.clone());
                }
                (css, js, raw_text)
            }
        };
        let text = String::from_utf8(bytes).expect("blanking keeps UTF-8 intact");
        let newlines = text.match_indices('\n').map(|(i, _)| i).collect();
        Self {
            path,
            kind,
            text,
            css,
            js,
            raw_text,
            newlines,
        }
    }

    fn finding(&self, offset: usize, rule: AppLintRule) -> AppLintFinding {
        let line = self.newlines.partition_point(|&n| n < offset) + 1;
        AppLintFinding {
            path: self.path.clone(),
            line,
            rule,
        }
    }

    fn lint_legacy(&self, findings: &mut Vec<AppLintFinding>) {
        for range in &self.css {
            for offset in ungated_hover_offsets(&self.text[range.clone()]) {
                findings.push(self.finding(range.start + offset, AppLintRule::UngatedHover));
            }
        }
        for range in &self.js {
            for offset in action_btn_state_offsets(&self.text[range.clone()]) {
                findings.push(self.finding(range.start + offset, AppLintRule::ActionBtnAsState));
            }
            for (offset, variant) in variant_without_base(&self.text[range.clone()]) {
                findings.push(self.finding(
                    range.start + offset,
                    AppLintRule::VariantWithoutBase { variant },
                ));
            }
        }
        for tag in self.tags() {
            if let Some((offset, variant)) = tag
                .attribute("class")
                .and_then(|(offset, value)| Some((offset, lone_variant(value)?)))
            {
                findings.push(self.finding(offset, AppLintRule::VariantWithoutBase { variant }));
            }
            for (offset, handler) in tag.event_handlers() {
                let decoded = decode_html_entities(handler);
                if !action_btn_state_offsets(&decoded).is_empty() {
                    findings.push(self.finding(offset, AppLintRule::ActionBtnAsState));
                }
                for (_, variant) in variant_without_base(&decoded) {
                    findings
                        .push(self.finding(offset, AppLintRule::VariantWithoutBase { variant }));
                }
            }
        }
    }

    fn tags(&self) -> impl Iterator<Item = Tag<'_>> {
        let markup = if self.kind == FileKind::Html {
            &self.text
        } else {
            ""
        };
        HTML_TAG.captures_iter(markup).filter_map(|capture| {
            let offset = capture.get(0)?.start();
            if self
                .css
                .iter()
                .chain(&self.js)
                .chain(&self.raw_text)
                .any(|body| body.contains(&offset))
            {
                return None;
            }
            Some(Tag {
                offset,
                name: capture.get(1)?.as_str(),
                attrs: capture.get(2)?,
            })
        })
    }

    fn references(&self) -> Vec<AssetReference<'_>> {
        let mut assets = Vec::new();
        let base = Some(self.path.as_str());
        for tag in self.tags() {
            let (attr, kind) = if tag.is("link")
                && tag.attr("rel").is_some_and(|rel| {
                    rel.split_ascii_whitespace()
                        .any(|word| word.eq_ignore_ascii_case("stylesheet"))
                }) {
                ("href", FileKind::Css)
            } else if tag.is("script") {
                ("src", FileKind::Js)
            } else {
                continue;
            };
            if let Some(url) = tag.attr(attr) {
                assets.push(AssetReference { url, base, kind });
            }
        }
        for range in &self.css {
            for capture in code_captures(&CSS_IMPORT, &self.text[range.clone()], b"\"'") {
                if let Some(url) = (1..=3).find_map(|group| capture.get(group)) {
                    assets.push(AssetReference {
                        url: url.as_str(),
                        base,
                        kind: FileKind::Css,
                    });
                }
            }
        }
        for range in &self.js {
            let js = &self.text[range.clone()];
            for capture in code_captures(&JS_CSS_HREF, js, b"\"'`") {
                let raw = capture.get(2).unwrap().as_str();
                let stripped = raw.trim().split(['?', '#']).next().unwrap_or_default();
                let normalized = stripped.strip_prefix('/').unwrap_or(stripped);
                let url = if capture.get(1).is_some() && normalized == THEME_API_SUFFIX {
                    THEME_PATH
                } else {
                    raw
                };
                assets.push(AssetReference {
                    url,
                    base: None,
                    kind: FileKind::Css,
                });
            }
            for capture in code_captures(&JS_IMPORT, js, b"\"'`") {
                let url = capture.get(1).unwrap().as_str();
                if url.starts_with(['.', '/']) {
                    assets.push(AssetReference {
                        url,
                        base,
                        kind: FileKind::Js,
                    });
                }
            }
        }
        assets
    }

    fn lint_controls(&self, findings: &mut Vec<AppLintFinding>) -> Vec<Control<'_>> {
        self.tags()
            .filter_map(|tag| {
                let classes = tag.classes();
                if lone_variant(classes).is_some() {
                    return None;
                }
                if tag.is("button")
                    && !classes
                        .split_ascii_whitespace()
                        .any(|class| LUCIDOS_BUTTON_CLASSES.contains(&class))
                {
                    findings.push(self.finding(tag.offset, AppLintRule::BareNativeButton));
                }
                if tag.is("select")
                    && tag.attr("multiple").is_none()
                    && tag
                        .attr("size")
                        .and_then(|size| size.trim().parse::<u32>().ok())
                        .is_none_or(|size| size <= 1)
                    && !classes
                        .split_ascii_whitespace()
                        .any(|class| class == "lucidos-select")
                {
                    findings.push(self.finding(tag.offset, AppLintRule::BareNativeSelect));
                }
                let checkbox = tag.is("input")
                    && tag
                        .attr("type")
                        .is_some_and(|value| value.eq_ignore_ascii_case("checkbox"));
                if !checkbox && !classes.split_ascii_whitespace().any(shared_class) {
                    return None;
                }
                if let Some((offset, style)) = tag.attribute("style") {
                    let properties = inline_overrides(style);
                    if !properties.is_empty() {
                        findings.push(self.finding(offset, override_rule(properties)));
                    }
                }
                Some(Control {
                    tag: tag.name,
                    id: tag.attr("id"),
                    classes,
                })
            })
            .collect()
    }

    fn lint_overrides(&self, controls: &[Control<'_>], findings: &mut Vec<AppLintFinding>) {
        for range in &self.css {
            for (offset, rule) in css_overrides(&self.text[range.clone()], controls) {
                findings.push(self.finding(range.start + offset, rule));
            }
        }
    }
}

static STYLE_CLOSE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</style\s*>").unwrap());
static SCRIPT_CLOSE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</script\s*>").unwrap());
static TEXTAREA_CLOSE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)</textarea\s*>").unwrap());
static HTML_TAG_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<(/)?([a-zA-Z][\w:-]*)((?:\s+(?:[^'">]|'[^']*'|\"[^\"]*\")*)?)/?>"#).unwrap()
});

struct RawElementBodies {
    css: Vec<Range<usize>>,
    js: Vec<Range<usize>>,
    raw_text: Vec<Range<usize>>,
}

fn attr_value<'a>(after_name: &'a str, target: &str) -> Option<&'a str> {
    HTML_ATTR.captures_iter(after_name).find_map(|capture| {
        let attr = capture.get(1)?;
        attr.as_str().eq_ignore_ascii_case(target).then(|| {
            (2..=4)
                .find_map(|group| capture.get(group))
                .map_or("", |value| value.as_str())
        })
    })
}

fn is_self_closing_start_tag(after_name: &str) -> bool {
    let last_attr_end = HTML_ATTR
        .find_iter(after_name)
        .last()
        .map_or(0, |m| m.end());
    let tail = &after_name[last_attr_end..];
    tail.ends_with('/') && tail.bytes().all(|b| b == b'/' || b.is_ascii_whitespace())
}

fn integration_point_tag(foreign_root: &str, name: &str, after_name: &str) -> Option<&'static str> {
    let points: &[&str] = match foreign_root {
        "svg" => &["foreignobject", "desc", "title"],
        "math" => &["mi", "mo", "mn", "ms", "mtext"],
        _ => return None,
    };
    points
        .iter()
        .copied()
        .find(|point| name.eq_ignore_ascii_case(point))
        .or_else(|| {
            (foreign_root == "math"
                && name.eq_ignore_ascii_case("annotation-xml")
                && attr_value(after_name, "encoding").is_some_and(|enc| {
                    let decoded = decode_html_entities(enc);
                    ["text/html", "application/xhtml+xml"]
                        .iter()
                        .any(|mime| decoded.eq_ignore_ascii_case(mime))
                }))
            .then_some("annotation-xml")
        })
}

fn raw_element_bodies(markup: &str) -> RawElementBodies {
    let mut css = Vec::new();
    let mut js = Vec::new();
    let mut raw_text = Vec::new();
    let mut scopes: Vec<(&'static str, bool)> = Vec::new();
    let mut cursor = 0;
    while let Some(capture) = HTML_TAG_TOKEN.captures_at(markup, cursor) {
        let whole = capture.get(0).unwrap();
        let current_foreign = scopes
            .last()
            .and_then(|(tag, foreign)| foreign.then_some(*tag));
        if !scopes.is_empty() {
            if let Some(cdata_rel) = markup[cursor..whole.start()].find("<![CDATA[") {
                let cdata_open = cursor + cdata_rel;
                let cdata_body = cdata_open + "<![CDATA[".len();
                let cdata_end = markup[cdata_body..]
                    .find("]]>")
                    .map_or(markup.len(), |end_rel| cdata_body + end_rel + "]]>".len());
                raw_text.push(cdata_open..cdata_end);
                cursor = cdata_end;
                if cursor >= markup.len() {
                    break;
                }
                continue;
            }
        }
        let is_close = capture.get(1).is_some();
        let name_match = capture.get(2).unwrap();
        let name = name_match.as_str();
        let body_start = whole.end();
        if is_close {
            if let Some(pos) = scopes
                .iter()
                .rposition(|(open, _)| open.eq_ignore_ascii_case(name))
            {
                scopes.truncate(pos);
            }
            cursor = body_start;
            continue;
        }
        let after_name = &markup[name_match.end()..whole.end() - 1];
        let self_closing = is_self_closing_start_tag(after_name);
        if name.eq_ignore_ascii_case("svg") {
            if !self_closing {
                scopes.push(("svg", true));
            }
            cursor = body_start;
            continue;
        }
        if name.eq_ignore_ascii_case("math") {
            if !self_closing {
                scopes.push(("math", true));
            }
            cursor = body_start;
            continue;
        }
        if let Some(tag) = current_foreign
            .and_then(|foreign_root| integration_point_tag(foreign_root, name, after_name))
        {
            if !self_closing {
                scopes.push((tag, false));
            }
            cursor = body_start;
            continue;
        }
        let (close_re, target) = if name.eq_ignore_ascii_case("style") {
            (&*STYLE_CLOSE, &mut css)
        } else if name.eq_ignore_ascii_case("script") {
            (&*SCRIPT_CLOSE, &mut js)
        } else if name.eq_ignore_ascii_case("textarea") {
            (&*TEXTAREA_CLOSE, &mut raw_text)
        } else {
            cursor = body_start;
            continue;
        };
        if current_foreign.is_some() && self_closing {
            cursor = body_start;
            continue;
        }
        if let Some(close) = close_re.find_at(markup, body_start) {
            target.push(body_start..close.start());
            cursor = close.end();
        } else {
            target.push(body_start..markup.len());
            break;
        }
    }
    RawElementBodies { css, js, raw_text }
}

fn decode_html_entities(input: &str) -> Cow<'_, str> {
    if !input.contains('&') {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let decoded = after
            .find([';', '&'])
            .filter(|&end| after.as_bytes()[end] == b';')
            .and_then(|semi| {
                let entity = &after[..semi];
                let ch = if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else if entity.eq_ignore_ascii_case("quot") {
                    Some('"')
                } else if entity.eq_ignore_ascii_case("apos") {
                    Some('\'')
                } else if entity.eq_ignore_ascii_case("grave") {
                    Some('`')
                } else if entity.eq_ignore_ascii_case("amp") {
                    Some('&')
                } else if entity.eq_ignore_ascii_case("lt") {
                    Some('<')
                } else if entity.eq_ignore_ascii_case("gt") {
                    Some('>')
                } else {
                    None
                }?;
                Some((ch, semi + 1))
            });
        if let Some((ch, consumed)) = decoded {
            out.push(ch);
            rest = &after[consumed..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn blank(bytes: &mut [u8], range: Range<usize>) {
    for b in &mut bytes[range] {
        if *b != b'\n' {
            *b = b' ';
        }
    }
}

fn blank_html_comments(bytes: &mut [u8]) {
    let mut i = 0;
    while let Some(start) = find(bytes, i, b"<!--") {
        let end = find(bytes, start + 4, b"-->").map_or(bytes.len(), |e| e + 3);
        blank(bytes, start..end);
        i = end;
    }
}

fn blank_css_comments(bytes: &mut [u8], range: Range<usize>) {
    let mut i = range.start;
    while i < range.end {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i, range.end),
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let end = find(&bytes[..range.end], i + 2, b"*/").map_or(range.end, |e| e + 2);
                blank(bytes, i..end);
                i = end;
            }
            _ => i += 1,
        }
    }
}

fn blank_js_comments(bytes: &mut [u8], range: Range<usize>) {
    let mut i = range.start;
    while i < range.end {
        match bytes[i] {
            b'"' | b'\'' | b'`' => i = skip_string(bytes, i, range.end),
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                let end = bytes[i..range.end]
                    .iter()
                    .position(|b| *b == b'\n')
                    .map_or(range.end, |p| i + p);
                blank(bytes, i..end);
                i = end;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let end = find(&bytes[..range.end], i + 2, b"*/").map_or(range.end, |e| e + 2);
                blank(bytes, i..end);
                i = end;
            }
            _ => i += 1,
        }
    }
}

fn skip_string(bytes: &[u8], start: usize, end: usize) -> usize {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < end {
        match bytes[i] {
            b'\\' => i += 2,
            b if b == quote => return i + 1,
            _ => i += 1,
        }
    }
    end
}

fn find(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

// Walk CSS delimiters outside strings, attributes, and functional values.
// The offset belongs to the first non-whitespace character of each part.
fn css_parts<'a>(css: &'a str, delimiters: &'a [u8]) -> impl Iterator<Item = (usize, &'a str, u8)> {
    let bytes = css.as_bytes();
    let mut start = 0;
    let mut i = 0;
    let mut depth = 0usize;
    std::iter::from_fn(move || {
        while i < bytes.len() {
            let token = bytes[i];
            match token {
                b'"' | b'\'' => {
                    i = skip_string(bytes, i, bytes.len());
                    continue;
                }
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth = depth.saturating_sub(1),
                b'\\' => {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                _ => {}
            }
            if depth == 0 && delimiters.contains(&token) {
                let part = &css[start..i];
                let trimmed = part.trim_start();
                let offset = i - trimmed.len();
                i += 1;
                start = i;
                return Some((offset, trimmed, token));
            }
            i += 1;
        }
        if start < i {
            let trailing = css[start..].trim_start();
            start = i;
            return Some((i - trailing.len(), trailing, 0));
        }
        None
    })
}

fn ungated_hover_offsets(css: &str) -> Vec<usize> {
    let mut gates = Vec::new();
    let mut offsets = Vec::new();
    for (offset, header, end) in css_parts(css, b"{};") {
        match end {
            b'{' => {
                let gate = header.strip_prefix("@media").is_some_and(is_hover_gate);
                if !header.starts_with('@') && header.contains(":hover") && !gates.contains(&true) {
                    offsets.push(offset);
                }
                gates.push(gate);
            }
            b'}' => {
                gates.pop();
            }
            _ => {}
        }
    }
    offsets
}

struct Control<'a> {
    tag: &'a str,
    id: Option<&'a str>,
    classes: &'a str,
}

fn shared_class(class: &str) -> bool {
    LUCIDOS_BUTTON_CLASSES.contains(&class) || OTHER_INTERACTIVE_CLASSES.contains(&class)
}

static SELECTOR_CLASS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.([\w-]+)").unwrap());
static SELECTOR_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"#([\w-]+)").unwrap());
static SELECTOR_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-zA-Z][\w-]*").unwrap());
static SELECTOR_CHECKBOX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\[\s*type\s*=\s*(?:checkbox|'checkbox'|\"checkbox\")\s*\]"#).unwrap()
});

fn strip_parens(selector: &str) -> String {
    let mut out = String::with_capacity(selector.len());
    let bytes = selector.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let end = skip_string(bytes, i, bytes.len());
                if depth == 0 {
                    out.push_str(&selector[i..end]);
                }
                i = end;
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            _ => {
                let ch = selector[i..].chars().next().unwrap();
                if depth == 0 {
                    out.push(ch);
                }
                i += ch.len_utf8();
            }
        }
    }
    out
}

fn targets_control(selector: &str, controls: &[Control<'_>], nested: bool) -> bool {
    css_parts(selector, b",").any(|(_, selector, _)| {
        // Inspect the subject, not a control named as an ancestor, sibling,
        // or :has() child of a styled wrapper.
        let Some((_, subject, _)) = css_parts(selector.trim_end(), b" \n\r\t>+~")
            .filter(|(_, part, _)| !part.is_empty())
            .last()
        else {
            return false;
        };
        let direct = subject.split([':', '[']).next().unwrap_or_default();
        if direct.contains('&') && nested {
            return true;
        }
        let classes: Vec<_> = SELECTOR_CLASS
            .captures_iter(direct)
            .map(|c| c.get(1).unwrap().as_str())
            .collect();
        if classes
            .iter()
            .any(|class| shared_class(class) || VARIANT_CLASSES.contains(class))
        {
            return true;
        }
        let tag = SELECTOR_TAG.find(direct).map(|m| m.as_str());
        let flat_subject = strip_parens(subject);
        if tag.is_none_or(|tag| tag.eq_ignore_ascii_case("input"))
            && SELECTOR_CHECKBOX.is_match(&flat_subject)
        {
            return true;
        }
        let ids: Vec<_> = SELECTOR_ID
            .captures_iter(direct)
            .map(|c| c.get(1).unwrap().as_str())
            .collect();
        (!classes.is_empty() || !ids.is_empty())
            && controls.iter().any(|control| {
                tag.is_none_or(|tag| control.tag.eq_ignore_ascii_case(tag))
                    && classes.iter().all(|class| {
                        control
                            .classes
                            .split_ascii_whitespace()
                            .any(|c| c == *class)
                    })
                    && ids.iter().all(|id| control.id == Some(*id))
            })
    })
}

fn override_property(declaration: &str) -> Option<String> {
    let property = declaration.split_once(':')?.0.trim().to_ascii_lowercase();
    let family = |base: &str| {
        property == base
            || property
                .strip_prefix(base)
                .is_some_and(|rest| rest.starts_with('-'))
    };
    let size = property
        .strip_prefix("min-")
        .or_else(|| property.strip_prefix("max-"))
        .unwrap_or(&property);
    if matches!(size, "width" | "height" | "inline-size" | "block-size")
        || [
            "appearance",
            "background",
            "border",
            "outline",
            "padding",
            "font",
            "flex",
            "text-decoration",
        ]
        .into_iter()
        .any(family)
        || matches!(
            property.as_str(),
            "color"
                | "box-shadow"
                | "line-height"
                | "letter-spacing"
                | "opacity"
                | "transform"
                | "scale"
                | "box-sizing"
                | "aspect-ratio"
                | "fill"
                | "stroke"
        )
    {
        Some(property)
    } else {
        None
    }
}

fn inline_overrides(style: &str) -> BTreeSet<String> {
    let mut bytes = style.as_bytes().to_vec();
    let len = bytes.len();
    blank_css_comments(&mut bytes, 0..len);
    let style = String::from_utf8(bytes).expect("blanking keeps UTF-8 intact");
    css_parts(&style, b";")
        .filter_map(|(_, part, _)| override_property(part))
        .collect()
}

fn override_rule(properties: BTreeSet<String>) -> AppLintRule {
    AppLintRule::SharedComponentOverride {
        properties: properties.into_iter().collect::<Vec<_>>().join("`, `"),
    }
}

fn css_overrides(css: &str, controls: &[Control<'_>]) -> Vec<(usize, AppLintRule)> {
    struct Block {
        target: Option<usize>,
        properties: BTreeSet<String>,
    }
    let mut blocks: Vec<Block> = Vec::new();
    let mut overrides = Vec::new();
    for (offset, part, end) in css_parts(css, b"{};") {
        if end == b'{' {
            let parent = blocks.last().and_then(|block| block.target);
            let target = if part.starts_with('@') {
                parent
            } else {
                targets_control(part, controls, parent.is_some()).then_some(offset)
            };
            blocks.push(Block {
                target,
                properties: BTreeSet::new(),
            });
        } else if let Some(block) = blocks.last_mut() {
            if let Some(property) = block.target.and_then(|_| override_property(part)) {
                block.properties.insert(property);
            }
            if end == b'}' {
                let block = blocks.pop().expect("last block exists");
                if let Some(target) = block.target.filter(|_| !block.properties.is_empty()) {
                    overrides.push((target, override_rule(block.properties)));
                }
            }
        }
    }
    overrides
}

fn is_hover_gate(condition: &str) -> bool {
    let compact: String = condition
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    compact
        .replace(")or(", "),(")
        .split(',')
        .all(|query| query.contains("hover:hover)") && !query.starts_with("not"))
}

const STRING_LITERAL: &str = r#"'(?:[^'\\\n]|\\.)*'|"(?:[^"\\\n]|\\.)*"|`(?:[^`\\]|\\.)*`"#;

static CLASSLIST_SWAP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"classList\s*\.\s*(?:toggle|remove|replace)\s*\(([^)]*)").unwrap()
});
static TERNARY_OF_STRINGS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\?\s*({STRING_LITERAL})\s*:\s*({STRING_LITERAL})"
    ))
    .unwrap()
});
static CLASS_NAME_ASSIGNMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"className\s*=\s*({STRING_LITERAL})")).unwrap());
static STRING_LITERALS: LazyLock<Regex> = LazyLock::new(|| Regex::new(STRING_LITERAL).unwrap());
static BRANCH_KEYWORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(?:if|else)\b").unwrap());
static SELECTION_CONDITION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)==|active|selected|current|sort|filter|view|mode|tab|picked|chosen|checked|pressed",
    )
    .unwrap()
});

const BASE_CLASS: &str = "action-btn";
const SECONDARY_CLASS: &str = "action-btn-secondary";
const VARIANT_CLASSES: [&str; 3] = [SECONDARY_CLASS, "action-btn-confirm", "action-btn-danger"];

fn class_tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .filter(|t| !t.is_empty())
}

fn names_class(text: &str, class: &str) -> bool {
    class_tokens(text).any(|t| t == class)
}

fn action_btn_state_offsets(js: &str) -> Vec<usize> {
    let mut offsets = Vec::new();
    for c in CLASSLIST_SWAP.captures_iter(js) {
        let args = c.get(1).map_or("", |m| m.as_str());
        let swaps = STRING_LITERALS.find_iter(args).any(|s| {
            names_class(s.as_str(), BASE_CLASS) || names_class(s.as_str(), SECONDARY_CLASS)
        });
        if swaps {
            offsets.push(c.get(0).map_or(0, |m| m.start()));
        }
    }
    for c in TERNARY_OF_STRINGS.captures_iter(js) {
        let whole = c.get(0).expect("group 0 always matches");
        let picks_secondary = (1..=2).any(|g| {
            c.get(g)
                .is_some_and(|m| names_class(m.as_str(), SECONDARY_CLASS))
        });
        if picks_secondary && SELECTION_CONDITION.is_match(line_before(js, whole.start())) {
            offsets.push(whole.start());
        }
    }
    for c in CLASS_NAME_ASSIGNMENT.captures_iter(js) {
        let whole = c.get(0).expect("group 0 always matches");
        let value = c.get(1).map_or("", |m| m.as_str());
        if !names_class(value, SECONDARY_CLASS) {
            continue;
        }
        let context = lines_before(js, whole.start(), 3);
        if BRANCH_KEYWORD.is_match(context) && SELECTION_CONDITION.is_match(context) {
            offsets.push(whole.start());
        }
    }
    offsets
}

fn line_before(text: &str, offset: usize) -> &str {
    let start = text[..offset].rfind('\n').map_or(0, |p| p + 1);
    &text[start..offset]
}

fn lines_before(text: &str, offset: usize, count: usize) -> &str {
    let mut start = offset;
    for _ in 0..=count {
        match text[..start].rfind('\n') {
            Some(p) => start = p,
            None => return &text[..offset],
        }
    }
    &text[start + 1..offset]
}

static CLASS_ATTRIBUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\bclass\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap());

fn variant_without_base(text: &str) -> Vec<(usize, String)> {
    let attributes = CLASS_ATTRIBUTE
        .captures_iter(text)
        .filter_map(|c| Some((c.get(0)?.start(), c.get(1).or(c.get(2))?.as_str())));
    let assignments = CLASS_NAME_ASSIGNMENT
        .captures_iter(text)
        .filter_map(|c| Some((c.get(0)?.start(), c.get(1)?.as_str())));
    attributes
        .filter(|(offset, _)| !is_attribute_selector(text, *offset))
        .chain(assignments)
        .filter_map(|(offset, value)| Some((offset, lone_variant(value)?)))
        .collect()
}

fn lone_variant(classes: &str) -> Option<String> {
    (!names_class(classes, BASE_CLASS)).then_some(())?;
    VARIANT_CLASSES
        .iter()
        .find(|v| names_class(classes, v))
        .map(|v| (*v).to_owned())
}

fn is_attribute_selector(text: &str, offset: usize) -> bool {
    text[..offset].trim_end().ends_with('[')
}

#[cfg(test)]
#[path = "app_lint_tests.rs"]
mod tests;
