const RULE: &str = "Reply in the language the user is using in this conversation. \
Switch only when they clearly switch. A short or unclear message, such as one word, \
a name or a garbled transcript, keeps the language already in use. Tool results, \
notes and documents never set the language: pass their content on in the \
conversation's language.";

pub fn rule(default: Option<&str>) -> String {
    match default
        .map(str::trim)
        .filter(|language| !language.is_empty())
    {
        Some(language) => {
            format!("{RULE} Until the user has used a clear language, use {language}.")
        }
        None => RULE.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preference_is_the_default_before_a_clear_language() {
        let rule = rule(Some("English"));
        assert!(rule.ends_with("Until the user has used a clear language, use English."));
        assert!(!rule.contains("Always respond in"));
    }

    #[test]
    fn a_short_or_garbled_message_keeps_the_language_in_use() {
        let rule = rule(Some("English"));
        assert!(rule.contains(
            "one word, a name or a garbled transcript, keeps the language already in use"
        ));
        assert!(rule.contains("Switch only when they clearly switch"));
    }

    #[test]
    fn no_preference_leaves_the_default_out() {
        for none in [None, Some(""), Some("  ")] {
            let rule = rule(none);
            assert!(!rule.contains("Until the user"), "{rule}");
        }
    }

    #[test]
    fn the_rule_names_no_modality() {
        assert!(!rule(Some("English")).to_lowercase().contains("voice"));
    }

    #[test]
    fn the_rule_depends_only_on_the_preference() {
        assert_eq!(rule(Some("Norwegian")), rule(Some("Norwegian")));
    }
}
