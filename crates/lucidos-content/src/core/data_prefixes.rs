pub use lucidos_events::core::data_prefixes::*;

pub fn is_checked_whole(data_path: &str) -> bool {
    super::themes::is_theme_path(data_path) || super::workspace_fonts::is_font_path(data_path)
}

pub fn validate_data_write(
    data_dir: &std::path::Path,
    data_path: &str,
    bytes: &[u8],
) -> Result<(), String> {
    super::themes::validate_data_write(data_dir, data_path, bytes)?;
    super::workspace_fonts::validate_data_write(data_dir, data_path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_and_fonts_are_the_trees_checked_whole() {
        for path in [
            "themes/harbour.json",
            "fonts/brand/font.json",
            "fonts/brand/a.woff2",
        ] {
            assert!(is_checked_whole(path), "{path}");
        }
        for path in [
            "artifacts/fonts/a.woff2",
            "fontsy/a",
            "themesy.json",
            "fonts",
        ] {
            assert!(!is_checked_whole(path), "{path}");
        }
    }

    #[test]
    fn a_font_write_is_validated_and_other_paths_are_not() {
        let dir = std::path::Path::new("/nonexistent");
        let manifest = br#"{"label":"Brand","group":"sans","faces":[{"file":"a.woff2"}]}"#;
        assert!(validate_data_write(dir, "fonts/brand/font.json", manifest).is_ok());
        assert!(validate_data_write(dir, "fonts/brand/a.woff2", b"wOF2 bytes").is_ok());
        for (path, body) in [
            ("fonts/brand/index.html", b"<script>".as_slice()),
            ("fonts/brand/a.woff2", b"<html>".as_slice()),
            ("fonts/brand/font.json", b"{}".as_slice()),
            ("fonts/loose.woff2", b"wOF2 bytes".as_slice()),
        ] {
            assert!(
                validate_data_write(dir, path, body).is_err(),
                "accepted {path}"
            );
        }
        assert!(validate_data_write(dir, "artifacts/a.woff2", b"<html>").is_ok());
    }

    #[test]
    fn a_theme_may_name_only_an_installed_workspace_font_that_fits() {
        let dir = tempfile::tempdir().unwrap();
        let font = dir.path().join("fonts/brand");
        std::fs::create_dir_all(&font).unwrap();
        std::fs::write(
            font.join("font.json"),
            r#"{"label":"Brand","group":"sans","faces":[{"file":"a.woff2"}]}"#,
        )
        .unwrap();
        std::fs::write(font.join("a.woff2"), b"wOF2 bytes").unwrap();
        let write =
            |theme: &str| validate_data_write(dir.path(), "themes/mine.json", theme.as_bytes());

        assert!(write(r#"{"name":"x","fonts":{"ui":"ws-brand"}}"#).is_ok());
        let missing = write(r#"{"name":"x","fonts":{"ui":"ws-gone"}}"#).unwrap_err();
        assert!(
            missing.contains("not an installed workspace font"),
            "{missing}"
        );
        let unfit = write(r#"{"name":"x","fonts":{"mono":"ws-brand"}}"#).unwrap_err();
        assert!(unfit.contains("cannot be the code font"), "{unfit}");
    }
}
