use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReactionSide {
    Message,
    Reply,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct ReactionTarget {
    pub turn_event_id: Uuid,
    pub side: ReactionSide,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(tag = "type")]
pub enum Reactor {
    #[serde(rename = "human")]
    Human {
        device_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_id: Option<String>,
    },
    #[serde(rename = "agent")]
    Agent { thread_id: Uuid },
}

pub fn valid_reaction(value: &str) -> bool {
    value.graphemes(true).next() == Some(value) && emojis::get(value).is_some()
}

#[cfg(test)]
mod tests {
    #[test]
    fn reaction_requires_one_emoji() {
        for emoji in ["👍", "👍🏽", "👨‍👩‍👧", "🇳🇴", "❤️", "1️⃣"] {
            assert!(super::valid_reaction(emoji), "{emoji}");
        }
        for text in ["ok", "👍👍", "", "a👍", "1", "a", "👍\u{301}"] {
            assert!(!super::valid_reaction(text), "{text}");
        }
    }
}
