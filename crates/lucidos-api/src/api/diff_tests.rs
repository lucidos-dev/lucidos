use super::*;

#[test]
fn parse_hunk_header_no_count() {
    let hunk = parse_hunk_header("@@ -5 +5 @@").unwrap();
    assert_eq!(hunk.old_start, 5);
    assert_eq!(hunk.old_count, 1);
    assert_eq!(hunk.new_start, 5);
    assert_eq!(hunk.new_count, 1);
}

#[test]
fn parse_hunk_header_with_function_context() {
    let hunk = parse_hunk_header("@@ -10,3 +10,4 @@ fn main()").unwrap();
    assert_eq!(hunk.old_start, 10);
    assert_eq!(hunk.old_count, 3);
    assert_eq!(hunk.new_start, 10);
    assert_eq!(hunk.new_count, 4);
}

#[test]
fn parse_hunk_header_malformed() {
    assert!(parse_hunk_header("@@").is_none());
    assert!(parse_hunk_header("@@ -1").is_none());
}

#[test]
fn parse_range_basic() {
    assert_eq!(parse_range("5,3"), (5, 3));
    assert_eq!(parse_range("1"), (1, 1));
    assert_eq!(parse_range("0,0"), (0, 0));
}

#[test]
fn parse_diff_git_path_handles_quoted_form() {
    let line = r#"diff --git "a/dir/7_\360\237\247\256_HLL.py" "b/dir/7_\360\237\247\256_HLL.py""#;
    assert_eq!(parse_diff_git_path(line), "dir/7_🧮_HLL.py");
}

#[test]
fn parse_diff_git_path_handles_unquoted_form() {
    assert_eq!(
        parse_diff_git_path("diff --git a/src/main.rs b/src/main.rs"),
        "src/main.rs"
    );
}

#[test]
fn parse_diff_git_path_leaves_a_rename_to_its_own_line() {
    assert_eq!(
        parse_diff_git_path("diff --git a/old_name.rs b/new_name.rs"),
        ""
    );
}

#[test]
fn parse_diff_git_path_returns_empty_when_unparseable() {
    assert_eq!(parse_diff_git_path("diff --git malformed"), "");
    assert_eq!(parse_diff_git_path(""), "");
}

#[test]
fn unquote_git_path_decodes_octal_to_utf8() {
    assert_eq!(
        unquote_git_path(r#""7_\360\237\247\256_x.py""#),
        "7_🧮_x.py"
    );
}

#[test]
fn unquote_git_path_decodes_standard_escapes() {
    assert_eq!(unquote_git_path(r#""a\tb\nc\\d\"e""#), "a\tb\nc\\d\"e");
}

#[test]
fn unquote_git_path_passthrough_when_unquoted() {
    assert_eq!(unquote_git_path("plain/path.txt"), "plain/path.txt");
    assert_eq!(unquote_git_path(""), "");
    assert_eq!(unquote_git_path("\""), "\"");
}

#[test]
fn a_folder_name_ending_in_b_does_not_cut_the_path() {
    assert_eq!(
        parse_diff_git_path("diff --git a/docs b/i.png b/docs b/i.png"),
        "docs b/i.png"
    );
    let renamed = concat!(
        "diff --git a/i.png b/docs b/i.png\n",
        "similarity index 100%\n",
        "rename from i.png\n",
        "rename to docs b/i.png\n",
    );
    assert_eq!(parse_diff_output(renamed)[0].path, "docs b/i.png");
}
