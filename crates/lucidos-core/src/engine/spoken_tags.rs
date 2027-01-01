//! INVARIANT: The one grammar for transcriber tags in caller words.
//!
//! A transcriber writes non-speech as a tag: `[sigh]`, `(laughs)`. A closed
//! tag is not words. A tag closes only on its matching delimiter, and an
//! unclosed one counts as words, so no ending hides speech.

use std::ops::Range;

/// Reads caller text piece by piece, carrying the open tags between pieces.
///
/// Counts characters, not words, so a script written without spaces grows
/// with every piece that adds speech.
#[derive(Default)]
pub struct TagReader {
    closers: Vec<char>,
    open_tail: usize,
}

/// What one piece of caller text adds, read where it lands.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SpokenDelta {
    /// Spoken characters outside any tag.
    pub words: usize,
    /// Spoken characters inside a tag that is still open after this piece.
    pub tail: usize,
}

impl TagReader {
    pub fn after(text: &str) -> Self {
        let mut reader = Self::default();
        reader.read(text);
        reader
    }

    pub fn read(&mut self, text: &str) -> SpokenDelta {
        let mut delta = SpokenDelta::default();
        for c in text.chars() {
            let spoken = usize::from(c.is_alphanumeric());
            match c {
                '[' => self.closers.push(']'),
                '(' => self.closers.push(')'),
                ']' | ')' if self.closers.last() == Some(&c) => {
                    self.closers.pop();
                    if self.closers.is_empty() {
                        self.open_tail = 0;
                        delta.tail = 0;
                    }
                }
                _ if !self.closers.is_empty() => {
                    self.open_tail += spoken;
                    delta.tail += spoken;
                }
                _ => delta.words += spoken,
            }
        }
        delta
    }
}

/// Counts a whole text, open tail included, so no ending hides speech.
fn spoken_characters(text: &str) -> usize {
    let mut reader = TagReader::default();
    reader.read(text).words + reader.open_tail
}

pub fn has_spoken_words(text: &str) -> bool {
    spoken_characters(text) > 0
}

/// Byte ranges of the outermost closed tags, delimiters included.
///
/// An unclosed tag yields no range, so its words stay words.
pub fn closed_tags(text: &str) -> Vec<Range<usize>> {
    let mut tags = Vec::new();
    let mut closers = Vec::new();
    let mut opened_at = 0;
    for (at, c) in text.char_indices() {
        match c {
            '[' | '(' => {
                if closers.is_empty() {
                    opened_at = at;
                }
                closers.push(if c == '[' { ']' } else { ')' });
            }
            ']' | ')' if closers.last() == Some(&c) => {
                closers.pop();
                if closers.is_empty() {
                    tags.push(opened_at..at + c.len_utf8());
                }
            }
            _ => {}
        }
    }
    tags
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_tags_cover_only_tags_that_close() {
        let text = "[sigh] yes (laughs) [never closes";
        let tags: Vec<&str> = closed_tags(text).into_iter().map(|r| &text[r]).collect();
        assert_eq!(tags, ["[sigh]", "(laughs)"]);
    }

    #[test]
    fn a_nested_tag_is_one_range() {
        let text = "[clears (dry) throat] no";
        let tags: Vec<&str> = closed_tags(text).into_iter().map(|r| &text[r]).collect();
        assert_eq!(tags, ["[clears (dry) throat]"]);
    }

    #[test]
    fn a_mismatched_closer_leaves_the_tag_open() {
        assert!(closed_tags("[sigh no)").is_empty());
    }

    #[test]
    fn a_transcriber_tag_holds_no_spoken_characters() {
        assert_eq!(spoken_characters(" [sigh]"), 0);
        assert_eq!(spoken_characters("(laughs)"), 0);
        assert_eq!(spoken_characters(&format!("{}{}", " [", "sigh]")), 0);
        assert_eq!(spoken_characters("yes [sigh] ok"), 5);
        assert_eq!(spoken_characters("[clears (dry) throat] no"), 2);
        assert_eq!(
            spoken_characters("[this bracket never closes and runs on and on"),
            36,
            "an unclosed bracket is words"
        );
        assert_eq!(spoken_characters("请帮我重启电脑"), 7);
        assert_eq!(spoken_characters("请帮我重启电脑然后"), 9);
        assert_eq!(spoken_characters("um, uh"), 4, "filler words still count");
        assert_eq!(
            spoken_characters("sigh] yes"),
            7,
            "a stray closer hides nothing"
        );
    }

    #[test]
    fn a_whole_text_counts_its_unclosed_tail() {
        assert_eq!(spoken_characters(" [sigh"), 4);
        assert_eq!(spoken_characters("[sigh no"), 6);
        assert_eq!(
            spoken_characters("[sigh no)"),
            6,
            "only the matching delimiter closes a tag"
        );
        assert_eq!(spoken_characters("[a (b] c"), 3);
    }

    #[test]
    fn a_delta_is_read_where_it_lands() {
        let read = |before: &str, delta: &str| TagReader::after(before).read(delta);
        let spoken = |words, tail| SpokenDelta { words, tail };
        assert_eq!(read("", " [sigh"), spoken(0, 4), "an open tail");
        assert_eq!(read(" [sigh", "]"), spoken(0, 0), "a closer adds nothing");
        assert_eq!(read(" [", "sigh]"), spoken(0, 0), "a split tag closes");
        assert_eq!(read(" [sigh", "] no"), spoken(2, 0), "words after a closer");
        assert_eq!(read("", "[sigh no"), spoken(0, 6));
        assert_eq!(read("yes", " [sigh] ok"), spoken(2, 0));
        assert_eq!(
            read("[a] [b", "c] [d"),
            spoken(0, 1),
            "only the tail still open"
        );
        assert_eq!(
            read("[a (b", "c) d"),
            spoken(0, 2),
            "a nested closer keeps it open"
        );
        assert_eq!(read("请帮我", "重启"), spoken(2, 0));
    }
}
