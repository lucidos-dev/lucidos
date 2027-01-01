//! Tells the HTML tags in markdown that are markup from those the prose names.
//! The chat applies the same rule in `utils/bareHtmlTags.ts`.

use std::ops::Range;
use std::sync::LazyLock;

use pulldown_cmark::{Event, Tag, TagEnd};
use regex::Regex;

static TAG_OR_COMMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"<!--[\s\S]*?(?:-->|$)|<[!?][^>]*>|<(/?)([a-zA-Z][\w:-]*)((?:"[^"]*"|'[^']*'|[^'"<>])*)>"#,
    )
    .expect("the tag pattern is valid")
});
static UNQUOTED_VALUE_AT_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"=\s*[^\s"']+$"#).expect("the value pattern is valid"));

// INVARIANT: `bareHtmlTags.test.ts` checks these lists against an HTML parser.
const FITS_IN_PARAGRAPH: &str = "a abbr acronym area audio b base bdi bdo big br button canvas \
    cite code data datalist del dfn em embed font i iframe img input ins kbd label legend link \
    map mark math meta meter noscript object optgroup option output param picture progress q rp \
    rt ruby s samp script select slot small source span strike strong sub sup svg template \
    textarea time track tt u var video wbr";
const ENDS_PARAGRAPH: &str = "address article aside blockquote body caption center col colgroup \
    dd details dialog dir div dl dt fieldset figcaption figure footer form h1 h2 h3 h4 h5 h6 head \
    header hgroup hr html li main menu nav ol p pre section style summary table tbody td tfoot th \
    thead title tr ul";
const VOID: &str = "area base br col embed hr img input link meta param source track wbr";
const MEANS_SOMETHING_BARE: &str = "br hr wbr";
const END_TAG_IS_OPTIONAL: &str =
    "li p dt dd tr td th thead tbody tfoot colgroup rt rp option optgroup";
const FOREIGN_ROOTS: &str = "svg math";
const COPY_BLOCK_TAG: &str = "copy";

fn listed(names: &str, name: &str) -> bool {
    names.split_ascii_whitespace().any(|listed| listed == name)
}

pub(super) struct HtmlTag {
    /// The index of the event that holds the tag.
    pub event: usize,
    /// The tag's place in that event's text.
    pub range: Range<usize>,
    pub name: String,
    pub is_markup: bool,
}

#[derive(Default)]
struct Pairing {
    complete: bool,
    allowed: bool,
    within: Option<usize>,
    opener: Option<usize>,
}

/// Where a tag stands. `start` and `reach` index the open tags: an implied end
/// looks no lower than `start`, and an end tag looks no lower than `reach`.
#[derive(Clone, Copy, Default)]
struct Scope {
    flow: bool,
    start: usize,
    reach: usize,
}

#[derive(Default)]
struct Reader {
    tags: Vec<HtmlTag>,
    pairings: Vec<Pairing>,
    open: Vec<usize>,
}

/// Every tag and comment in `events`, in document order.
pub(super) fn html_tags(events: &[Event<'_>]) -> Vec<HtmlTag> {
    let mut reader = Reader::default();
    let mut scopes = vec![Scope::default()];
    for (index, event) in events.iter().enumerate() {
        let scope = scopes.last().copied().unwrap_or_default();
        let start = reader.open.len();
        match event {
            Event::Start(Tag::HtmlBlock) | Event::End(TagEnd::HtmlBlock) => {}
            Event::Start(tag) => scopes.push(match tag {
                Tag::TableCell | Tag::Item | Tag::BlockQuote(_) => Scope {
                    flow: matches!(tag, Tag::TableCell),
                    start,
                    reach: start,
                },
                _ => Scope { start, ..scope },
            }),
            Event::End(_) => {
                scopes.pop();
                reader.open.truncate(scope.start);
            }
            Event::Html(html) => reader.read(
                index,
                html,
                Scope {
                    flow: true,
                    ..scope
                },
            ),
            Event::InlineHtml(html) => reader.read(index, html, scope),
            _ => {}
        }
    }
    for index in 0..reader.tags.len() {
        reader.tags[index].is_markup |= reader.is_live(index);
    }
    reader.tags
}

impl Reader {
    fn read(&mut self, event: usize, html: &str, scope: Scope) {
        for found in TAG_OR_COMMENT.captures_iter(html) {
            let group = |at: usize| found.get(at).map_or("", |group| group.as_str());
            let index = self.tags.len();
            let name = group(2).to_ascii_lowercase();
            let attributes = group(3);
            let name_runs_on =
                attributes != "/" && attributes.starts_with(|c: char| !c.is_whitespace());
            let always_markup = name.is_empty() || (name == COPY_BLOCK_TAG && !name_runs_on);
            self.tags.push(HtmlTag {
                event,
                range: found.get(0).map_or(0..0, |tag| tag.range()),
                name,
                is_markup: always_markup,
            });
            self.pairings.push(Pairing::default());
            if always_markup || name_runs_on {
                continue;
            }
            if group(1).is_empty() {
                self.open(index, attributes, scope);
            } else {
                self.close(index, scope.reach);
            }
        }
    }

    fn open(&mut self, index: usize, attributes: &str, scope: Scope) {
        let name = self.tags[index].name.clone();
        let self_closed = attributes.ends_with('/') && !UNQUOTED_VALUE_AT_END.is_match(attributes);
        let foreign_root = self
            .open
            .iter()
            .copied()
            .find(|&open| listed(FOREIGN_ROOTS, &self.tags[open].name));
        let pairing = &mut self.pairings[index];
        if foreign_root.is_some() {
            pairing.allowed = true;
            pairing.within = foreign_root;
            pairing.complete = self_closed;
        } else {
            let is_void = listed(VOID, &name);
            let attributes = attributes.strip_suffix('/').unwrap_or(attributes).trim();
            pairing.allowed =
                listed(FITS_IN_PARAGRAPH, &name) || (scope.flow && listed(ENDS_PARAGRAPH, &name));
            pairing.complete = (is_void || self_closed)
                && (!attributes.is_empty() || listed(MEANS_SOMETHING_BARE, &name));
            if is_void {
                return;
            }
            if pairing.allowed {
                self.end_sibling_before(&name, scope.start);
            }
        }
        if !self_closed {
            self.open.push(index);
        }
    }

    fn close(&mut self, index: usize, reach: usize) {
        let name = &self.tags[index].name;
        let opener = self
            .open
            .iter()
            .rposition(|&open| self.tags[open].name == *name);
        let Some(at) = opener.filter(|&at| at >= reach) else {
            return;
        };
        self.pairings[index].opener = Some(self.open[at]);
        self.pairings[self.open[at]].complete = true;
        self.end_with_parent(at + 1);
        self.open.truncate(at);
    }

    fn end_with_parent(&mut self, from: usize) {
        for at in from..self.open.len() {
            let index = self.open[at];
            if listed(END_TAG_IS_OPTIONAL, &self.tags[index].name) {
                self.pairings[index].complete = true;
                self.pairings[index].within = at.checked_sub(1).map(|parent| self.open[parent]);
            }
        }
    }

    fn end_sibling_before(&mut self, name: &str, start: usize) {
        if !listed(END_TAG_IS_OPTIONAL, name) {
            return;
        }
        for at in (start..self.open.len()).rev() {
            let open_name = &self.tags[self.open[at]].name;
            if !listed(END_TAG_IS_OPTIONAL, open_name) {
                return;
            }
            if open_name == name {
                self.end_with_parent(at);
                self.open.truncate(at);
                return;
            }
        }
    }

    fn is_live(&self, index: usize) -> bool {
        let pairing = &self.pairings[index];
        match pairing.opener {
            Some(opener) => self.is_live(opener),
            None => {
                pairing.complete
                    && pairing.allowed
                    && pairing.within.is_none_or(|within| self.is_live(within))
            }
        }
    }
}
