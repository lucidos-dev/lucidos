use super::*;

const THEME: &str = r#"<link rel="stylesheet" href="/api/v1/sdk-iframe.css">"#;
const SDK: &str = r#"<script src="/api/v1/sdk.js"></script>"#;
const PAGE: &str = "apps/demo/index.html";
const STYLE: &str = "apps/demo/assets/app.css";
const SCRIPT: &str = "apps/demo/assets/app.js";

fn save(dir: &Path, path: &str, content: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[test]
fn app_lint_themed_html_rechecks_newly_referenced_assets_even_when_already_themed() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    save(dir, PAGE, THEME);
    save(dir, STYLE, "/* local */\n.action-btn { width: 4rem; }");
    save(
        dir,
        SCRIPT,
        "// local\nbutton.classList.toggle('action-btn', selected);",
    );
    assert!(app_lint_note_on_disk(dir, PAGE).is_none());

    let edited = format!("{THEME}\n<link href='assets/app.css?v=1' rel='stylesheet'>\n<script src='assets/app.js'></script>");
    let written = app_lint_note(PAGE, &edited, Some(dir));
    save(dir, PAGE, &edited);
    let saved = app_lint_note_on_disk(dir, PAGE);
    assert_eq!(written, saved);
    let note = saved.unwrap();
    assert!(note.contains(&format!("{STYLE}: line 2: ")), "{note}");
    assert!(note.contains(&format!("{SCRIPT}: line 2: ")), "{note}");
    assert!(
        note.contains("width") && note.contains("swapping"),
        "{note}"
    );
}

#[test]
fn app_lint_an_alias_targets_the_shared_control_but_not_its_wrapper() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let css = "/* app */\n.save { width: 4rem; background: red; }\nsection.save { width: 4rem; }\n.action-btn .wrapper { width: 4rem; }";
    save(dir, STYLE, css);
    let link = "<link rel='stylesheet' href='assets/app.css'>";
    save(dir, PAGE, &format!("{THEME}{link}<div class=save><button class='action-btn action-btn-secondary'>Save</button></div>"));
    assert!(app_lint_note_on_disk(dir, PAGE).is_none());

    save(
        dir,
        PAGE,
        &format!("{THEME}{link}<button class='save action-btn action-btn-secondary'>Save</button>"),
    );
    let note = app_lint_note_on_disk(dir, STYLE).unwrap();
    assert!(
        note.contains("1 problem(s)") && note.contains("line 2:"),
        "{note}"
    );
    assert!(
        note.contains("width") && note.contains("background"),
        "{note}"
    );
}

#[test]
fn app_lint_opt_in_by_css_import_rechecks_its_page_and_assets() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    save(dir, PAGE, "<link rel=stylesheet href=assets/app.css>\n<button class=save>Save</button>\n<select><option>One</option></select>");
    save(
        dir,
        STYLE,
        "@import './child.css';\n.toggle-switch { width: 4rem; }",
    );
    let child = "apps/demo/assets/child.css";
    save(dir, child, "/* no theme yet */");
    assert!(app_lint_note_on_disk(dir, PAGE).is_none());
    save(dir, child, "@import url('/api/v1/sdk-iframe.css?v=1');");
    let note = app_lint_note_on_disk(dir, child).unwrap();
    for expected in [
        format!("{PAGE}: line 2:"),
        format!("{PAGE}: line 3:"),
        format!("{STYLE}: line 2:"),
    ] {
        assert!(note.contains(&expected), "{expected}: {note}");
    }
}

#[test]
fn app_lint_opt_in_by_js_does_not_spill_over_to_an_unthemed_page() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let canvas = "apps/demo/canvas.html";
    let canvas_css = "apps/demo/canvas.css";
    save(
        dir,
        PAGE,
        &format!("{SDK}\n<script src='assets/app.js'></script>\n<button>Save</button>"),
    );
    save(
        dir,
        canvas,
        &format!("{SDK}\n<link rel=stylesheet href=canvas.css>\n<button>Play</button>"),
    );
    save(dir, canvas_css, ".action-btn { background: red; }");
    save(dir, SCRIPT, "// '/api/v1/sdk-iframe.css' is optional");
    assert!(app_lint_note_on_disk(dir, PAGE).is_none());
    save(dir, SCRIPT, "const link = document.createElement('link');\nlink.rel = 'stylesheet';\nlink.href = '/api/v1/sdk-iframe.css';\ndocument.head.append(link);");
    let note = app_lint_note_on_disk(dir, SCRIPT).unwrap();
    assert!(note.contains(&format!("{PAGE}: line 3:")), "{note}");
    for (path, html) in [
        (
            canvas,
            format!("{SDK}<link rel=stylesheet href=canvas.css><button>Play</button>"),
        ),
        (canvas_css, ".action-btn { background: red; }".into()),
    ] {
        assert!(app_lint_note_on_disk(dir, path).is_none());
        // The in-memory entry point used by write_file sees the same opt-out.
        assert!(app_lint_note(path, &html, Some(dir)).is_none());
    }
}

#[test]
fn app_lint_themed_tags_exempt_listboxes_lucidos_classes_placement_and_lone_variants() {
    let html = format!("{THEME}\n<!-- <button>Ignore</button> -->\n<select multiple></select>\n<select size=2></select>\n<select class=lucidos-select></select>\n<select size=1></select>\n<button class=save>Save</button>\n<button class=action-btn-secondary style='width: 4rem'>Cancel</button>\n<button class=action-btn style='padding: 1rem'>Save</button>\n<label class=toggle-switch style='width: 2rem; flex-shrink: 0'></label>\n<button class=icon-btn style='margin-inline: 1rem; align-self: start; grid-column: 1; order: 2'></button>\n<div style='width: 4rem'><button class=surface-close></button></div>\n<style>.toggle-switch {{ margin: 0; grid-area: top; }} .wrapper:has(.action-btn) {{ width: 4rem; }}</style>\n");
    let note = app_lint_note(PAGE, &html, None).unwrap();
    assert!(note.contains("5 problem(s)"), "{note}");
    for (line, message) in [
        (6, "select"),
        (7, "button"),
        (8, "without the base"),
        (9, "padding"),
        (10, "flex-shrink"),
    ] {
        assert!(
            note.lines()
                .any(|entry| entry.contains(&format!("line {line}:")) && entry.contains(message)),
            "{note}"
        );
    }
}

#[test]
fn app_lint_only_loads_local_asset_references_and_ignores_quoted_examples() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    save(
        dir,
        "apps/other/theme.css",
        "@import '/api/v1/sdk-iframe.css';",
    );
    save(
        dir,
        SCRIPT,
        r#"const example = `link.href = '/api/v1/sdk-iframe.css'`;"#,
    );
    let html = r#"
<link rel="stylesheet" href="../other/theme.css">
<link rel="stylesheet" href="/api/v1/apps/other/theme.css">
<link rel="preload" as="style" href="/api/v1/sdk-iframe.css">
<script src="assets/app.js"></script>
<style>.docs::before { content: '@import "/api/v1/sdk-iframe.css"'; }</style>
<button>Play</button>
"#;
    save(dir, PAGE, html);
    assert!(app_lint_note_on_disk(dir, PAGE).is_none());
    assert!(app_lint_note(PAGE, html, Some(dir)).is_none());
}

#[test]
fn app_lint_button_classes_match_every_iframe_exclusion_list() {
    let css = include_str!("../../../../lucidos-api/src/api/sdk_iframe.css");
    let excluded: Vec<_> = css.match_indices("button:where(:not(").collect();
    assert_eq!(excluded.len(), 4);
    for (start, prefix) in excluded {
        let (classes, _) = css[start + prefix.len()..].split_once("))").unwrap();
        let classes: Vec<_> = classes
            .split(',')
            .map(|class| class.trim().strip_prefix('.').unwrap())
            .collect();
        assert_eq!(classes, LUCIDOS_BUTTON_CLASSES);
    }
}

fn rules(path: &str, content: &str) -> Vec<(usize, AppLintRule)> {
    lint_app_file(path, content, None)
        .into_iter()
        .map(|f| (f.line, f.rule))
        .collect()
}

fn secondary_without_base() -> AppLintRule {
    AppLintRule::VariantWithoutBase {
        variant: SECONDARY_CLASS.to_string(),
    }
}

#[test]
fn only_app_html_css_and_js_files_are_linted() {
    let ungated = "a:hover { color: red; }";
    assert_eq!(rules("apps/demo/style.css", ungated).len(), 1);
    assert_eq!(rules("apps/demo/sub/dir/style.CSS", ungated).len(), 1);
    assert!(rules("artifacts/demo/style.css", ungated).is_empty());
    assert!(rules("apps/demo/manifest.json", ungated).is_empty());
    assert!(rules("apps/style.css", ungated).is_empty());
    assert!(rules("apps//style.css", ungated).is_empty());
}

#[test]
fn a_clean_file_and_a_non_app_path_get_no_note() {
    let clean = "@media (hover: hover) { a:hover { color: red; } }";
    assert_eq!(app_lint_note("apps/demo/style.css", clean, None), None);
    assert_eq!(
        app_lint_note("artifacts/page.html", "<style>a:hover{}</style>", None),
        None
    );
}

#[test]
fn an_ungated_hover_is_found_on_its_line() {
    let css = ".row { padding: 0; }\n\n.row:hover {\n  background: var(--bg-secondary);\n}\n";
    assert_eq!(
        rules("apps/demo/style.css", css),
        vec![(3, AppLintRule::UngatedHover)]
    );
}

#[test]
fn a_hover_inside_a_hover_media_query_is_clean() {
    for gate in [
        "@media (hover: hover)",
        "@media (hover:hover)",
        "@media (hover: hover) and (pointer: fine)",
        "@media screen and (any-hover: hover)",
    ] {
        let css = format!("{gate} {{\n  .row:hover {{ background: red; }}\n}}\n");
        assert!(rules("apps/demo/a.css", &css).is_empty(), "{gate}");
    }
}

#[test]
fn a_hover_inside_a_non_hover_media_query_is_still_ungated() {
    for gate in [
        "@media (max-width: 40rem)",
        "@media (hover: none)",
        "@media not (hover: hover)",
    ] {
        let css = format!("{gate} {{\n  .row:hover {{ background: red; }}\n}}\n");
        assert_eq!(
            rules("apps/demo/a.css", &css),
            vec![(2, AppLintRule::UngatedHover)],
            "{gate}"
        );
    }
}

#[test]
fn a_gate_reaches_a_hover_nested_deeper() {
    let css = "@media (hover: hover) {\n  @supports (display: grid) {\n    .a:hover { color: red; }\n  }\n  .b { &:hover { color: red; } }\n}\n";
    assert!(rules("apps/demo/a.css", css).is_empty());
}

#[test]
fn a_nested_hover_outside_any_gate_is_found() {
    let css = ".b {\n  color: blue;\n  &:hover { color: red; }\n}\n";
    assert_eq!(
        rules("apps/demo/a.css", css),
        vec![(3, AppLintRule::UngatedHover)]
    );
}

#[test]
fn a_hover_in_a_comment_or_string_is_ignored() {
    let css = "/* .a:hover { color: red; } */\n.b::after { content: \".c:hover {\"; }\n";
    assert!(rules("apps/demo/a.css", css).is_empty());
}

#[test]
fn hovers_in_an_html_style_block_are_found_on_the_file_line() {
    let html = "<!doctype html>\n<html>\n<head>\n<style>\n  .ok { color: red; }\n  button:hover { background: grey; }\n</style>\n</head>\n<body></body>\n</html>\n";
    assert_eq!(
        rules("apps/demo/index.html", html),
        vec![(6, AppLintRule::UngatedHover)]
    );
}

#[test]
fn a_style_block_inside_an_html_comment_is_ignored() {
    let html = "<!--\n<style> a:hover { color: red; } </style>\n-->\n<p>hi</p>\n";
    assert!(rules("apps/demo/index.html", html).is_empty());
}

#[test]
fn a_classlist_toggle_of_the_secondary_variant_is_found() {
    let js = "for (const b of buttons) {\n  b.classList.toggle('action-btn-secondary', b.dataset.sort !== sort);\n}\n";
    assert_eq!(
        rules("apps/demo/app.js", js),
        vec![(2, AppLintRule::ActionBtnAsState)]
    );
}

#[test]
fn a_classlist_remove_or_replace_of_the_variant_is_found() {
    let js = "el.classList.remove(\"action-btn-secondary\");\nother.classList.replace('action-btn', 'action-btn-secondary');\n";
    assert_eq!(
        rules("apps/demo/app.js", js),
        vec![
            (1, AppLintRule::ActionBtnAsState),
            (2, AppLintRule::ActionBtnAsState)
        ]
    );
}

#[test]
fn a_ternary_picking_the_variant_by_selection_is_found() {
    let js =
        "btn.className = s === state.sort ? 'action-btn' : 'action-btn action-btn-secondary';\n";
    assert_eq!(
        rules("apps/demo/app.js", js),
        vec![(1, AppLintRule::ActionBtnAsState)]
    );
}

#[test]
fn a_template_ternary_in_a_script_block_is_found() {
    let html = "<script>\nconst row = (f) => `<button class=\"action-btn ${f.active ? '' : 'action-btn-secondary'}\">${f.label}</button>`;\n</script>\n";
    assert_eq!(
        rules("apps/demo/index.html", html),
        vec![(2, AppLintRule::ActionBtnAsState)]
    );
}

#[test]
fn an_if_else_assigning_the_variant_by_selection_is_found() {
    let js = "if (view === current) {\n  btn.className = 'action-btn';\n} else {\n  btn.className = 'action-btn action-btn-secondary';\n}\n";
    assert_eq!(
        rules("apps/demo/app.js", js),
        vec![(4, AppLintRule::ActionBtnAsState)]
    );
}

#[test]
fn a_segmented_control_or_pill_filter_is_clean() {
    let js = "seg.querySelectorAll('.segmented-btn').forEach((b) => b.classList.toggle('active', b.dataset.view === view));\npill.setAttribute('aria-pressed', String(on));\n";
    assert!(rules("apps/demo/app.js", js).is_empty());
}

#[test]
fn building_a_secondary_button_once_is_clean() {
    let js = "const cancel = document.createElement('button');\ncancel.classList.add('action-btn', 'action-btn-secondary');\ncancel.className = 'action-btn action-btn-secondary';\n";
    assert!(rules("apps/demo/app.js", js).is_empty());
}

#[test]
fn a_ternary_choosing_the_variant_from_data_is_clean() {
    let js = "const cls = b.primary ? 'action-btn' : 'action-btn action-btn-secondary';\n";
    assert!(rules("apps/demo/app.js", js).is_empty());
}

#[test]
fn a_swap_in_a_comment_is_ignored() {
    let js = "// b.classList.toggle('action-btn-secondary', !on);\n/* el.classList.remove('action-btn') */\nconst url = 'https://example.com//x';\n";
    assert!(rules("apps/demo/app.js", js).is_empty());
}

#[test]
fn a_lone_variant_in_markup_is_found() {
    let html = "<div>\n  <button class=\"action-btn-secondary\">Cancel</button>\n  <button class='action-btn-danger'>Delete</button>\n</div>\n";
    assert_eq!(
        rules("apps/demo/index.html", html),
        vec![
            (2, secondary_without_base()),
            (
                3,
                AppLintRule::VariantWithoutBase {
                    variant: "action-btn-danger".to_string()
                }
            )
        ]
    );
}

#[test]
fn a_lone_variant_in_a_class_name_assignment_is_found() {
    let js = "const b = document.createElement('button');\nb.className = 'action-btn-confirm';\n";
    assert_eq!(
        rules("apps/demo/app.js", js),
        vec![(
            2,
            AppLintRule::VariantWithoutBase {
                variant: "action-btn-confirm".to_string()
            }
        )]
    );
}

#[test]
fn a_variant_with_its_base_is_clean() {
    let html = "<button class=\"action-btn action-btn-secondary\">Cancel</button>\n<button class=\"action-btn action-btn-confirm\">Apply</button>\n<button class=\"action-btn\">Save</button>\n<script>\nb.className = 'action-btn action-btn-danger';\nconst h = `<button class=\"${'action-btn'} action-btn-secondary\">x</button>`;\n</script>\n";
    assert!(rules("apps/demo/index.html", html).is_empty());
}

#[test]
fn a_lone_variant_in_an_html_comment_is_ignored() {
    let html = "<!-- <button class=\"action-btn-secondary\">old</button> -->\n<p>hi</p>\n";
    assert!(rules("apps/demo/index.html", html).is_empty());
}

#[test]
fn a_class_selector_in_css_is_not_a_class_list() {
    let css = ".action-btn-secondary { margin: 0; }\n";
    assert!(rules("apps/demo/a.css", css).is_empty());
}

#[test]
fn the_note_names_the_path_each_line_and_its_fix() {
    let html = "<style>\nbutton:hover { background: grey; }\n</style>\n<button class=\"action-btn-secondary\">x</button>\n";
    let note = app_lint_note("apps/demo/index.html", html, None).expect("two findings");
    assert!(note.starts_with("\n\n[APP LINT] apps/demo/index.html: 2 problem(s)."));
    assert!(note.contains("line 2: a `:hover` rule outside `@media (hover: hover)`"));
    assert!(note.contains("line 4: `action-btn-secondary` without the base `action-btn`"));
    assert!(note.contains("write `class=\"action-btn action-btn-secondary\"`"));
}

#[test]
fn the_note_lists_at_most_the_cap_and_counts_the_rest() {
    let css: String = (0..MAX_LISTED_FINDINGS + 3)
        .map(|i| format!(".r{i}:hover {{ color: red; }}\n"))
        .collect();
    let note = app_lint_note("apps/demo/a.css", &css, None).expect("findings");
    assert_eq!(note.matches("\n  line ").count(), MAX_LISTED_FINDINGS);
    assert!(note.ends_with("…and 3 more of the same kinds."));
}

#[test]
fn a_file_with_multibyte_text_keeps_its_line_numbers() {
    let css = "/* Schöne Grüße 👋 */\n.a::before { content: \"→\"; }\n.a:hover { color: red; }\n";
    assert_eq!(
        rules("apps/demo/a.css", css),
        vec![(3, AppLintRule::UngatedHover)]
    );
}

#[test]
fn a_comment_spanning_lines_keeps_the_line_numbers_after_it() {
    let css = "/* Schöne\nGrüße 👋\nthird */\n.a:hover { color: red; }\n";
    assert_eq!(
        rules("apps/demo/a.css", css),
        vec![(4, AppLintRule::UngatedHover)]
    );
    let html = "<!-- one\ntwo -->\n<style>\n/* a\nb */\n.a:hover { color: red; }\n</style>\n";
    assert_eq!(
        rules("apps/demo/index.html", html),
        vec![(6, AppLintRule::UngatedHover)]
    );
}

#[test]
fn a_repeated_finding_on_one_line_is_listed_once() {
    let html = "<button class=\"action-btn-danger\">A</button><button class=\"action-btn-secondary\">B</button><button class=\"action-btn-danger\">C</button>\n";
    assert_eq!(
        rules("apps/demo/index.html", html),
        vec![
            (
                1,
                AppLintRule::VariantWithoutBase {
                    variant: "action-btn-danger".to_string()
                }
            ),
            (1, secondary_without_base())
        ]
    );
}

#[test]
fn a_media_query_with_a_branch_that_allows_touch_is_no_gate() {
    for gate in [
        "@media (hover: hover), (max-width: 40rem)",
        "@media (max-width: 40rem), (hover: hover)",
        "@media (hover: hover) or (max-width: 40rem)",
    ] {
        let css = format!("{gate} {{\n  .row:hover {{ background: red; }}\n}}\n");
        assert_eq!(
            rules("apps/demo/a.css", &css),
            vec![(2, AppLintRule::UngatedHover)],
            "{gate}"
        );
    }
    let both = "@media (hover: hover), (any-hover: hover) {\n  .row:hover { color: red; }\n}\n";
    assert!(rules("apps/demo/a.css", both).is_empty());
}

#[test]
fn a_class_attribute_selector_is_not_a_class_list() {
    let html = "<style>\n  [class=\"action-btn-secondary\"] { margin: 0; }\n</style>\n<script>\nconst b = document.querySelector('[class=\"action-btn-danger\"]');\nconst c = document.querySelector('button[ class = \"action-btn-confirm\" ]');\n</script>\n";
    assert!(rules("apps/demo/index.html", html).is_empty());
    let js = "const b = document.querySelector('[class=\"action-btn-danger\"]');\n";
    assert!(rules("apps/demo/app.js", js).is_empty());
}

#[test]
fn app_lint_resolves_served_app_route_assets_and_api_url_theme_loads() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let html = "<link rel=\"stylesheet\" href=\"/app/demo/assets/app.css\">\n\
                <script>const l = document.createElement('link'); l.href = lucidos.apiUrl('/sdk-iframe.css');</script>\n\
                <button>Raw</button>\n";
    let css = ".action-btn { width: 8rem; }\n";
    save(dir, PAGE, html);
    save(dir, STYLE, css);

    let from_html = app_lint_note_on_disk(dir, PAGE).unwrap();
    assert!(
        from_html.contains("  line 3: ") && from_html.contains("<button>"),
        "{from_html}"
    );
    assert!(
        from_html.contains(&format!("{STYLE}: line 1: ")),
        "{from_html}"
    );

    let from_css = app_lint_note(STYLE, css, Some(dir)).unwrap();
    assert!(
        from_css.contains(&format!("[APP LINT] {STYLE}:")) && from_css.contains("  line 1: "),
        "{from_css}"
    );
}

#[test]
fn app_lint_flags_id_and_checkbox_state_overrides_without_flagging_has_wrappers() {
    let html = format!(
        "{THEME}\n\
         <style>\n\
           #save {{ width: 9rem; }}\n\
           input[type=checkbox]:checked {{ background: red; }}\n\
           .row:has(input[type=checkbox]) {{ background: blue; }}\n\
         </style>\n\
         <div class=\"row\"><input type=\"checkbox\"><button id=\"save\" class=\"action-btn\">Save</button></div>\n"
    );
    let found = rules(PAGE, &html);
    assert_eq!(
        found,
        vec![
            (
                3,
                AppLintRule::SharedComponentOverride {
                    properties: "width".to_string()
                }
            ),
            (
                4,
                AppLintRule::SharedComponentOverride {
                    properties: "background".to_string()
                }
            ),
        ]
    );
}

#[test]
fn app_lint_ignores_literal_markup_inside_textarea_and_keeps_inline_handler_checks() {
    let html = format!(
        "{THEME}\n\
         <textarea class=\"text-input\"><button>Snippet</button><select><option>A</option></select></textarea>\n\
         <button class=\"action-btn\" onclick=\"this.className='action-btn-secondary'\">Go</button>\n\
         <button class=\"action-btn\" onclick=\"this.className=&quot;action-btn-secondary&quot;\">Escaped</button>\n\
         <button class=\"action-btn\" onclick=\"this.className=&#39;action-btn-secondary&#39;\">Numeric</button>\n"
    );
    assert_eq!(
        rules(PAGE, &html),
        vec![
            (3, secondary_without_base()),
            (4, secondary_without_base()),
            (5, secondary_without_base()),
        ]
    );
}

#[test]
fn app_lint_parses_raw_elements_sequentially_and_accepts_slashless_api_url() {
    let script_with_textarea_string = format!(
        "{THEME}\n\
         <script>const tpl = '<textarea>';</script>\n\
         <button>Raw</button>\n\
         <textarea class=\"text-input\">ok</textarea>\n"
    );
    assert_eq!(
        rules(PAGE, &script_with_textarea_string),
        vec![(3, AppLintRule::BareNativeButton)]
    );

    let textarea_with_theme_script =
        "<textarea><script>link.href = lucidos.apiUrl('/sdk-iframe.css');</script></textarea>\n\
         <button>Play</button>\n";
    assert!(rules(PAGE, textarea_with_theme_script).is_empty());

    let slashless_api_url = "<script>link.href = lucidos.apiUrl('sdk-iframe.css');</script>\n\
         <button>Raw</button>\n";
    assert_eq!(
        rules(PAGE, slashless_api_url),
        vec![(2, AppLintRule::BareNativeButton)]
    );

    let self_closing_svg_style = format!(
        "{THEME}\n\
         <svg><style/></svg>\n\
         <button>Save</button>\n\
         <button class=\"action-btn\" onclick=\"this.className=&grave;action-btn-secondary&grave;\">Go</button>\n"
    );
    assert_eq!(
        rules(PAGE, &self_closing_svg_style),
        vec![
            (3, AppLintRule::BareNativeButton),
            (4, secondary_without_base()),
        ]
    );

    let html_namespace_script_slash = format!(
        "{THEME}\n\
         <script/>button.className = 'action-btn-secondary';</script>\n\
         <svg/><script/>button.className = 'action-btn-secondary';</script>\n\
         <svg><foreignObject><script/>button.className = 'action-btn-secondary';</script></foreignObject></svg>\n"
    );
    assert_eq!(
        rules(PAGE, &html_namespace_script_slash),
        vec![
            (2, secondary_without_base()),
            (3, secondary_without_base()),
            (4, secondary_without_base()),
        ]
    );

    let svg_style_unquoted_attr_slash =
        "<svg><style data-path=/assets/>.row:hover { color: red; }</style></svg>\n";
    assert_eq!(
        rules(PAGE, svg_style_unquoted_attr_slash),
        vec![(1, AppLintRule::UngatedHover)]
    );

    let mathml_and_cdata = format!(
        "{THEME}\n\
         <math><annotation-xml encoding=\"text/html\"><script/>button.className = 'action-btn-secondary';</script></annotation-xml></math>\n\
         <math><annotation-xml encoding=\"text&#47;html\"><script/>button.className = 'action-btn-secondary';</script></annotation-xml></math>\n\
         <math><mtext><script/>button.className = 'action-btn-secondary';</script></mtext></math>\n\
         <math><mtext><![CDATA[</mtext>]]><script/>button.className = 'action-btn-secondary';</script></mtext></math>\n\
         <svg><text><![CDATA[</svg>]]></text><style/></svg><button>Save</button>\n\
         <svg><text><![CDATA[<button>Literal</button>]]></text></svg>\n"
    );
    assert_eq!(
        rules(PAGE, &mathml_and_cdata),
        vec![
            (2, secondary_without_base()),
            (3, secondary_without_base()),
            (4, secondary_without_base()),
            (5, secondary_without_base()),
            (6, AppLintRule::BareNativeButton),
        ]
    );
}

#[test]
fn app_lint_disk_rejects_symlinks_surfaces_root_errors_and_bounds_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.css"), ".action-btn { width: 4rem; }").unwrap();
    std::fs::write(
        outside.join("index.html"),
        format!("{THEME}\n<button>Raw</button>"),
    )
    .unwrap();

    // Symlinked app root surfaces an explicit error note on disk rather than silently returning None.
    std::fs::create_dir_all(dir.join("apps")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("apps/linked")).unwrap();
    let linked_note = app_lint_note_on_disk(dir, "apps/linked/index.html").unwrap();
    assert!(
        linked_note.contains("could not read the file back to lint it"),
        "{linked_note}"
    );

    // Symlinked asset inside a real app is rejected by O_NOFOLLOW and never read.
    save(
        dir,
        PAGE,
        &format!("{THEME}\n<link rel=\"stylesheet\" href=\"assets/app.css\">\n<button class=\"action-btn\">Save</button>\n"),
    );
    std::fs::create_dir_all(dir.join("apps/demo/assets")).unwrap();
    std::os::unix::fs::symlink(
        outside.join("secret.css"),
        dir.join("apps/demo/assets/app.css"),
    )
    .unwrap();
    assert!(app_lint_note_on_disk(dir, PAGE).is_none());

    // Oversized referenced asset is skipped by the size bound while the written file still lints.
    std::fs::remove_file(dir.join("apps/demo/assets/app.css")).unwrap();
    let huge_css = format!(
        "/*{}*/\n.action-btn {{ width: 4rem; }}",
        "a".repeat(1024 * 1024 + 64)
    );
    save(dir, STYLE, &huge_css);
    let oversized_note = app_lint_note_on_disk(dir, STYLE).unwrap();
    assert!(
        oversized_note.contains("file exceeds lint size limit"),
        "{oversized_note}"
    );
    assert!(app_lint_note_on_disk(dir, PAGE).is_none());
}

#[test]
fn an_app_folder_swapped_for_a_link_is_not_linted() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let outside = tmp.path().join("outside");
    save(&data, PAGE, THEME);
    save(&outside, PAGE, &format!("{THEME}\n<button>Raw</button>"));
    let app = data.join("apps/demo");
    let (link, target) = (app.clone(), outside.join("apps/demo"));
    crate::core::pinned_path::swap_hook::before_next_use(&app, move || {
        std::fs::rename(&link, link.with_extension("aside")).unwrap();
        std::os::unix::fs::symlink(target, link).unwrap();
    });
    let note = app_lint_note_on_disk(&data, PAGE).unwrap();
    assert!(app.is_symlink(), "the swap never ran");
    assert!(note.contains("replaced by a symlink"), "{note}");
}
