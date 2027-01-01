use lucidos_api::api::diff::{parse_diff_output, DiffFile};

#[test]
fn parse_modified_file_diff() {
    let input = concat!(
        "diff --git a/src/main.rs b/src/main.rs\n",
        "--- a/src/main.rs\n",
        "+++ b/src/main.rs\n",
        "@@ -1,3 +1,4 @@\n",
        " fn main() {\n",
        "-    println!(\"old\");\n",
        "+    println!(\"new\");\n",
        "+    println!(\"extra\");\n",
        " }\n",
    );
    let files = parse_diff_output(input);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "src/main.rs");
    assert_eq!(files[0].status, "modified");
    assert_eq!(files[0].hunks.len(), 1);
    assert_eq!(files[0].hunks[0].old_start, 1);
    assert_eq!(files[0].hunks[0].old_count, 3);
    assert_eq!(files[0].hunks[0].new_start, 1);
    assert_eq!(files[0].hunks[0].new_count, 4);
    assert_eq!(files[0].hunks[0].lines.len(), 5);
}

#[test]
fn parse_added_file_diff() {
    let input = concat!(
        "diff --git a/new.rs b/new.rs\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/new.rs\n",
        "@@ -0,0 +1,2 @@\n",
        "+fn new_fn() {\n",
        "+}\n",
    );
    let files = parse_diff_output(input);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].status, "added");
    assert_eq!(files[0].path, "new.rs");
}

#[test]
fn parse_deleted_file_diff() {
    let input = concat!(
        "diff --git a/old.rs b/old.rs\n",
        "deleted file mode 100644\n",
        "--- a/old.rs\n",
        "+++ /dev/null\n",
        "@@ -1,2 +0,0 @@\n",
        "-fn old_fn() {\n",
        "-}\n",
    );
    let files = parse_diff_output(input);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].status, "deleted");
    assert_eq!(files[0].path, "old.rs");
}

#[test]
fn parse_multiple_files() {
    let input = concat!(
        "diff --git a/a.rs b/a.rs\n",
        "--- a/a.rs\n",
        "+++ b/a.rs\n",
        "@@ -1 +1 @@\n",
        "-old\n",
        "+new\n",
        "diff --git a/b.rs b/b.rs\n",
        "--- a/b.rs\n",
        "+++ b/b.rs\n",
        "@@ -1 +1 @@\n",
        "-x\n",
        "+y\n",
    );
    let files = parse_diff_output(input);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].path, "a.rs");
    assert_eq!(files[1].path, "b.rs");
}

#[test]
fn parse_empty_diff() {
    let files = parse_diff_output("");
    assert!(files.is_empty());
}

#[test]
fn parse_diff_output_filters_engine_injected_paths() {
    let input = concat!(
        "diff --git a/.lucidos-workspace b/.lucidos-workspace\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/.lucidos-workspace\n",
        "@@ -0,0 +1,2 @@\n",
        "+/Users/me/workspaces/dev\n",
        "+abc-uuid\n",
        "diff --git a/.lucidos/bin/lucidos b/.lucidos/bin/lucidos\n",
        "new file mode 120000\n",
        "--- /dev/null\n",
        "+++ b/.lucidos/bin/lucidos\n",
        "@@ -0,0 +1 @@\n",
        "+/usr/local/bin/lucidos\n",
        "diff --git a/.claude/skills/lucidos-cli/SKILL.md b/.claude/skills/lucidos-cli/SKILL.md\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/.claude/skills/lucidos-cli/SKILL.md\n",
        "@@ -0,0 +1,2 @@\n",
        "+# lucidos-cli skill\n",
        "+content\n",
        "diff --git a/src/real.rs b/src/real.rs\n",
        "--- a/src/real.rs\n",
        "+++ b/src/real.rs\n",
        "@@ -1 +1 @@\n",
        "-old\n",
        "+new\n",
    );
    let files = parse_diff_output(input);
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["src/real.rs"],
        "engine-injected paths must be filtered from parse_diff_output, got: {:?}",
        paths
    );
}

#[test]
fn parse_binary_file_skipped() {
    let input = concat!(
        "diff --git a/image.png b/image.png\n",
        "new file mode 100644\n",
        "Binary files /dev/null and b/image.png differ\n",
    );
    let files = parse_diff_output(input);
    assert_eq!(files.len(), 1);
    assert!(files[0].hunks.is_empty());
}

#[test]
fn parse_rename_diff() {
    let input = concat!(
        "diff --git a/old_name.rs b/new_name.rs\n",
        "similarity index 100%\n",
        "rename from old_name.rs\n",
        "rename to new_name.rs\n",
    );
    let files = parse_diff_output(input);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "new_name.rs");
    assert!(files[0].hunks.is_empty());
}

#[test]
fn parse_multiple_hunks() {
    let input = concat!(
        "diff --git a/lib.rs b/lib.rs\n",
        "--- a/lib.rs\n",
        "+++ b/lib.rs\n",
        "@@ -1,2 +1,2 @@\n",
        "-old1\n",
        "+new1\n",
        " same\n",
        "@@ -10,3 +10,4 @@\n",
        " ctx\n",
        "-old2\n",
        "+new2\n",
        "+extra\n",
        " ctx\n",
    );
    let files = parse_diff_output(input);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].hunks.len(), 2);
    assert_eq!(files[0].hunks[0].old_start, 1);
    assert_eq!(files[0].hunks[0].lines.len(), 3);
    assert_eq!(files[0].hunks[1].old_start, 10);
    assert_eq!(files[0].hunks[1].lines.len(), 5);
}

#[test]
fn parse_no_newline_at_eof() {
    let input = concat!(
        "diff --git a/f.rs b/f.rs\n",
        "--- a/f.rs\n",
        "+++ b/f.rs\n",
        "@@ -1 +1 @@\n",
        "-old\n",
        "\\ No newline at end of file\n",
        "+new\n",
        "\\ No newline at end of file\n",
    );
    let files = parse_diff_output(input);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].hunks[0].lines.len(), 2);
}

#[test]
fn parse_added_file_with_quoted_unicode_path() {
    let input = concat!(
        r#"diff --git "a/dir/7_\360\237\247\256_HLL.py" "b/dir/7_\360\237\247\256_HLL.py""#,
        "\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        r#"+++ "b/dir/7_\360\237\247\256_HLL.py""#,
        "\n",
        "@@ -0,0 +1 @@\n",
        "+content\n",
    );
    let files = parse_diff_output(input);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "dir/7_🧮_HLL.py");
    assert_eq!(files[0].status, "added");
    assert!(
        !files[0].path.contains("diff --git"),
        "raw diff header must never become the displayed filename, got: {:?}",
        files[0].path
    );
}

fn parse_one_hunk(old: u32, new: u32, body: &[&str]) -> Vec<DiffFile> {
    parse_diff_output(&format!(
        "diff --git a/src/seen.sql b/src/seen.sql\n--- a/src/seen.sql\n+++ b/src/seen.sql\n\
         @@ -1,{old} +1,{new} @@\n{}\n",
        body.join("\n")
    ))
}

#[test]
fn an_added_line_that_looks_like_a_header_stays_a_line() {
    for line in [
        "+++ b/.lucidos/x",
        "+++ b/README.md",
        r#"+++ "b/.lucidos/x""#,
        "+++ /dev/null",
    ] {
        let files = parse_one_hunk(1, 3, &[" evil", line, "+more"]);
        assert_eq!(files.len(), 1, "{line} hid the file");
        assert_eq!(files[0].path, "src/seen.sql", "{line}");
        assert_eq!(files[0].status, "modified", "{line}");
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines.len(), 3, "{line}");
        assert_eq!(lines[1].line_type, "addition");
        assert_eq!(lines[1].content, line[1..]);
    }
}

#[test]
fn a_deleted_line_that_looks_like_a_header_stays_a_line() {
    for line in ["--- a/comment", "--- /dev/null"] {
        let files = parse_one_hunk(3, 1, &[" kept", line, "-more"]);
        assert_eq!(files.len(), 1, "{line}");
        assert_eq!(files[0].status, "modified", "{line}");
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines.len(), 3, "{line}");
        assert_eq!(lines[1].line_type, "deletion");
        assert_eq!(lines[1].content, line[1..]);
    }
}

#[test]
fn the_file_after_a_hunk_without_a_final_newline_is_still_read() {
    let input = concat!(
        "diff --git a/a.txt b/a.txt\n",
        "--- a/a.txt\n",
        "+++ b/a.txt\n",
        "@@ -1 +1 @@\n",
        "-old\n",
        "\\ No newline at end of file\n",
        "+++ b/new\n",
        "\\ No newline at end of file\n",
        "diff --git a/b.txt b/b.txt\n",
        "--- a/b.txt\n",
        "+++ b/b.txt\n",
        "@@ -1 +1 @@\n",
        "-x\n",
        "+y\n",
    );
    let files = parse_diff_output(input);
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["a.txt", "b.txt"]);
    assert_eq!(files[0].hunks[0].lines.len(), 2);
}

#[test]
fn a_path_with_a_space_has_no_trailing_tab() {
    let input = concat!(
        "diff --git a/my notes.md b/my notes.md\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/my notes.md\t\n",
        "@@ -0,0 +1 @@\n",
        "+text\n",
    );
    assert_eq!(parse_diff_output(input)[0].path, "my notes.md");
}

#[test]
fn a_quoted_path_with_a_space_has_no_trailing_tab() {
    let input = concat!(
        r#"diff --git "a/old \303\270.md" "b/new \303\270.md""#,
        "\n",
        r#"--- "a/old \303\270.md""#,
        "\t\n",
        r#"+++ "b/new \303\270.md""#,
        "\t\n",
        "@@ -1 +1 @@\n",
        "-a\n",
        "+b\n",
    );
    assert_eq!(parse_diff_output(input)[0].path, "new ø.md");
}

#[test]
fn a_pure_rename_to_a_quoted_path_is_unquoted() {
    let input = concat!(
        r#"diff --git a/plain.png "b/\303\270.png""#,
        "\n",
        "similarity index 100%\n",
        "rename from plain.png\n",
        r#"rename to "\303\270.png""#,
        "\n",
    );
    assert_eq!(parse_diff_output(input)[0].path, "ø.png");
}

#[test]
fn a_file_with_no_text_hunks_keeps_its_added_or_deleted_status() {
    for (mode, status) in [("new", "added"), ("deleted", "deleted")] {
        for tail in ["", "Binary files differ\n"] {
            let input = format!(
                "diff --git a/docs b/i.png b/docs b/i.png\n{mode} file mode 100644\n\
                 index 0000000..e69de29\n{tail}"
            );
            let files = parse_diff_output(&input);
            assert_eq!(files[0].path, "docs b/i.png");
            assert_eq!(files[0].status, status, "{mode} {tail:?}");
        }
    }
}
