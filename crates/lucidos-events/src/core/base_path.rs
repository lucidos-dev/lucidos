pub fn inject_base_href(html: &str, prefix: &str) -> String {
    if prefix == "/" {
        return html.to_string();
    }
    inject_base_href_always(html, prefix)
}

pub fn inject_base_href_always(html: &str, prefix: &str) -> String {
    insert_into_head(html, &format!("<base href=\"{}\">", escape_attr(prefix)))
}

pub fn gateway_port() -> Option<String> {
    std::env::var("LUCIDOS_GATEWAY_PORT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn inject_gateway_port(html: &str, port: Option<&str>) -> String {
    match port {
        None => html.to_string(),
        Some(port) => insert_into_head(
            html,
            &format!(
                "<meta name=\"lucidos-gateway-port\" content=\"{}\">",
                escape_attr(port)
            ),
        ),
    }
}

pub fn workspace_id() -> Option<String> {
    std::env::var("LUCIDOS_WORKSPACE_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn api_port() -> Option<String> {
    std::env::var("LUCIDOS_API_PORT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn inject_workspace_id(html: &str, id: Option<&str>) -> String {
    match id {
        None => html.to_string(),
        Some(id) => insert_into_head(
            html,
            &format!(
                "<meta name=\"lucidos-workspace-id\" content=\"{}\">",
                escape_attr(id)
            ),
        ),
    }
}

pub fn escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn insert_into_head(html: &str, tag: &str) -> String {
    let at = head_insert_offset(html);
    let mut out = String::with_capacity(html.len() + tag.len());
    out.push_str(&html[..at]);
    out.push_str(tag);
    out.push_str(&html[at..]);
    out
}

/// INVARIANT: Byte offset the first head child belongs at, case-insensitively: just past
/// `<head …>`, else just past `<html …>`, else just past a leading doctype,
/// else the very start.
///
/// The fallbacks are for an app document the engine did not author. A tag ahead
/// of a doctype would drop the page into quirks mode. The parser opens a head
/// for a tag that arrives before the document's own.
fn head_insert_offset(html: &str) -> usize {
    static OPENERS: std::sync::LazyLock<[regex::Regex; 3]> = std::sync::LazyLock::new(|| {
        ["<head\\b[^>]*>", "<html\\b[^>]*>", "<!doctype\\b[^>]*>"]
            .map(|p| regex::Regex::new(&format!("(?i){p}")).expect("head opener regex"))
    });
    OPENERS
        .iter()
        .find_map(|re| re.find(html))
        .map_or(0, |m| m.end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inject_base_href_after_head() {
        let html = "<html><head><meta charset=\"utf-8\"></head><body>x</body></html>";
        let out = inject_base_href(html, "/dev/");
        assert!(out.contains("<head><base href=\"/dev/\"><meta charset=\"utf-8\">"));
    }

    #[test]
    fn inject_base_href_root_is_noop() {
        let html = "<html><head></head></html>";
        assert_eq!(inject_base_href(html, "/"), html);
    }

    #[test]
    fn inject_base_href_always_roots_relative_assets_at_the_prefix() {
        let html = "<html><head></head></html>";
        assert_eq!(
            inject_base_href_always(html, "/"),
            "<html><head><base href=\"/\"></head></html>"
        );
    }

    #[test]
    fn inject_base_href_prepends_without_head() {
        let html = "<p>x</p>";
        assert_eq!(
            inject_base_href(html, "/dev/"),
            "<base href=\"/dev/\"><p>x</p>"
        );
    }

    #[test]
    fn a_document_without_a_head_falls_back_outwards_and_never_past_the_doctype() {
        assert_eq!(
            insert_into_head(
                r#"<!DOCTYPE html><html lang="en"><body>x</body></html>"#,
                "<i>"
            ),
            r#"<!DOCTYPE html><html lang="en"><i><body>x</body></html>"#
        );
        assert_eq!(
            insert_into_head("<!DOCTYPE html><body><header>h</header></body>", "<i>"),
            "<!DOCTYPE html><i><body><header>h</header></body>"
        );
    }

    #[test]
    fn inject_gateway_port_after_head() {
        let html = "<html><head><meta charset=\"utf-8\"></head><body>x</body></html>";
        let out = inject_gateway_port(html, Some("5251"));
        assert!(out.contains(
            "<head><meta name=\"lucidos-gateway-port\" content=\"5251\"><meta charset=\"utf-8\">"
        ));
    }

    #[test]
    fn inject_gateway_port_none_is_noop() {
        let html = "<html><head></head></html>";
        assert_eq!(inject_gateway_port(html, None), html);
    }

    #[test]
    fn inject_gateway_port_prepends_without_head() {
        let html = "<p>x</p>";
        assert_eq!(
            inject_gateway_port(html, Some("5252")),
            "<meta name=\"lucidos-gateway-port\" content=\"5252\"><p>x</p>"
        );
    }

    #[test]
    fn inject_gateway_port_escapes_the_value() {
        let out = inject_gateway_port(
            "<html><head></head></html>",
            Some("5251\"><script>alert(1)</script>"),
        );
        assert!(!out.contains("<script>"), "{out}");
        assert!(out.contains("&quot;&gt;&lt;script&gt;"), "{out}");
    }

    #[test]
    fn inject_workspace_id_after_head() {
        let html = "<html><head><meta charset=\"utf-8\"></head><body>x</body></html>";
        let out = inject_workspace_id(html, Some("myws"));
        assert!(out.contains(
            "<head><meta name=\"lucidos-workspace-id\" content=\"myws\"><meta charset=\"utf-8\">"
        ));
    }

    #[test]
    fn inject_workspace_id_none_is_noop() {
        let html = "<html><head></head></html>";
        assert_eq!(inject_workspace_id(html, None), html);
    }

    #[test]
    fn inject_workspace_id_escapes_the_value() {
        let out = inject_workspace_id(
            "<html><head></head></html>",
            Some("a\"><script>alert(1)</script>&x"),
        );
        assert!(
            out.contains("content=\"a&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;&amp;x\">"),
            "{out}"
        );
        assert!(!out.contains("<script>"), "{out}");
    }

    #[test]
    fn inject_base_href_escapes_the_prefix() {
        let out = inject_base_href(
            "<html><head></head></html>",
            "/a\"><script>alert(1)</script><b c=\"",
        );
        assert!(!out.contains("<script>"), "{out}");
        assert!(out.contains("&quot;&gt;&lt;script&gt;"), "{out}");
    }

    #[test]
    fn direct_access_still_carries_both_metas_without_a_base() {
        let html = "<html><head><title>x</title></head></html>";
        let out = inject_workspace_id(
            &inject_gateway_port(&inject_base_href(html, "/"), Some("5251")),
            Some("myws"),
        );
        assert!(!out.contains("<base"), "{out}");
        assert!(out.contains("content=\"5251\""), "{out}");
        assert!(out.contains("content=\"myws\""), "{out}");
    }

    #[test]
    fn base_href_and_gateway_port_compose() {
        let html = "<html><head><title>x</title></head></html>";
        let out = inject_gateway_port(&inject_base_href(html, "/dev/"), Some("5251"));
        assert!(out.contains(
            "<head><meta name=\"lucidos-gateway-port\" content=\"5251\"><base href=\"/dev/\"><title>x</title>"
        ));
    }
}
