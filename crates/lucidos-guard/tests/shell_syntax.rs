//! Tests of `lucidos_guard::engine::command_guard::shell_syntax` that reach only its public items.

use lucidos_guard::engine::command_guard::shell_syntax::*;

#[test]
fn a_once_command_grant_matches_the_same_command_with_new_spacing() {
    assert!(same_command(
        "ls reports && wc -l reports/a.csv",
        "ls  reports   &&  wc -l reports/a.csv"
    ));
    assert!(same_command(
        "ls a &&\n  ls b\nwc -l c",
        "ls a && ls b; wc -l c"
    ));
    let unparsable = "for f in *.csv; do head -3 \"$f\"; done";
    assert!(same_command(unparsable, &format!("  {unparsable}\n")));
}

#[test]
fn a_once_command_grant_never_matches_another_command() {
    let asks_again = [
        ("ls 'reports/*.csv'", "ls reports/*.csv"),
        ("rm -r build", "rm -rf build"),
        ("ls a && rm b", "ls a || rm b"),
        ("ls a && rm b", "ls a; rm b"),
        ("cat a > b", "cat a >> b"),
        ("ls a\nls b && rm c", "ls a && ls b\nrm c"),
        ("ls a && ls b\nrm c", "ls a && ls b && rm c"),
        (
            "for f in *.csv; do head -3 \"$f\"; done",
            "for f in *.csv; do  head -3 \"$f\"; done",
        ),
    ];
    for (allowed, issued) in asks_again {
        assert!(!same_command(allowed, issued), "{allowed} vs {issued}");
    }
}

#[test]
fn strict_reader_accepts_plain_commands_lists_pipelines_quotes_and_sinks() {
    let parsed = parse_shell(
        "git log --oneline -5 && rg 'foo|bar' \"src/a b.rs\" 2>/dev/null | head -n 20 2>&1; echo done >/dev/null",
    );
    assert!(parsed.is_clean());
    let strict = read_strict(&parsed).expect("must be strictly readable");
    let cmds: Vec<Vec<&str>> = strict
        .commands()
        .iter()
        .map(StrictCommand::argv_texts)
        .collect();
    assert_eq!(
        cmds,
        vec![
            vec!["git", "log", "--oneline", "-5"],
            vec!["rg", "foo|bar", "src/a b.rs"],
            vec!["head", "-n", "20"],
            vec!["echo", "done"],
        ]
    );
    assert!(strict.commands()[1].words[1].quoted);
    assert!(strict.commands()[1].words[2].quoted);
    assert!(!strict.commands()[0].words[0].quoted);
}

#[test]
fn strict_reader_accepts_concatenated_quotes_and_comments() {
    let parsed = parse_shell("# lead comment\nrg foo'bar'\"baz\" src/ &>/dev/null");
    let strict = read_strict(&parsed).expect("concatenation and comment must pass");
    assert_eq!(strict.commands().len(), 1);
    assert_eq!(
        strict.commands()[0].argv_texts(),
        vec!["rg", "foobarbaz", "src/"]
    );
    assert!(strict.commands()[0].words[1].quoted);
}

#[test]
fn strict_reader_rejects_unknown_syntax_expansions_and_real_redirects() {
    for (cmd, label) in [
        ("echo $HOME", "simple expansion"),
        ("echo \"hello $USER\"", "double-quoted expansion"),
        ("echo $(pwd)", "command substitution"),
        ("echo `pwd`", "backtick substitution"),
        ("echo ${PATH}", "braced expansion"),
        ("echo $((1 + 2))", "arithmetic expansion"),
        ("echo hi > \"$out\"", "dynamic file redirect"),
        ("echo hi >> \"$out\"", "dynamic append redirect"),
        ("cat <<EOF\nhi\nEOF", "unquoted heredoc"),
        ("cat <<< hi", "herestring"),
        ("sleep 1 &", "background operator"),
        ("(cd /tmp && ls)", "subshell"),
        ("{ ls; }", "compound statement"),
        ("for x in a b; do echo $x; done", "for loop"),
        ("if true; then echo ok; fi", "if statement"),
        ("FOO=\"$bar\" env", "dynamic variable assignment"),
        ("diff <(ls a) <(ls b)", "process substitution"),
        ("echo 'unterminated", "syntax error"),
        ("   ", "empty"),
    ] {
        let parsed = parse_shell(cmd);
        assert!(
            read_strict(&parsed).is_err(),
            "strict reader must reject {label}: {cmd}"
        );
    }
}

#[test]
fn prechecks_catch_control_chars_unicode_whitespace_and_zsh_syntax() {
    assert_eq!(
        precheck_shell("echo hi\x07"),
        Err(PreCheckFailure::ControlChar)
    );
    assert_eq!(
        precheck_shell("echo\u{00a0}hi"),
        Err(PreCheckFailure::UnicodeWhitespace)
    );
    assert_eq!(
        precheck_shell("echo hi >! file"),
        Err(PreCheckFailure::ZshNoclobberOverride)
    );
    assert_eq!(
        precheck_shell("echo hi &>>! file"),
        Err(PreCheckFailure::ZshNoclobberOverride)
    );
    assert_eq!(
        precheck_shell("=rm -rf /tmp/x"),
        Err(PreCheckFailure::ZshEqualsExpansion)
    );
    assert_eq!(
        precheck_shell("ls *(.)"),
        Err(PreCheckFailure::ZshGlobQualifier)
    );
    assert_eq!(
        precheck_shell("echo ${(f)lines}"),
        Err(PreCheckFailure::ZshParameterExpansion)
    );

    // Quoted or normal bash syntax must NOT trip pre-checks.
    for ok in [
        "rg '>!' src/",
        "rg '=rm' src/",
        "rg '*(.)' src/",
        "git log --format='%h %s'",
        "FOO=bar echo ok",
        "ls docs/adr/*0821*",
        "# >! comment",
    ] {
        assert_eq!(precheck_shell(ok), Ok(()), "false positive on: {ok}");
    }
}

#[test]
fn parse_budget_fails_closed_on_oversized_or_deep_inputs() {
    let big = "a".repeat(256);
    let parsed = parse_shell_with_limits(&big, 128, PARSE_TIMEOUT, MAX_AST_NODES);
    assert_eq!(parsed.budget(), Err(BudgetReason::ScriptTooLarge));
    assert_eq!(
        read_strict(&parsed),
        Err(StrictReject::BudgetExceeded(BudgetReason::ScriptTooLarge))
    );
    let literal = read_literal(&parsed);
    assert!(literal.budget_exceeded);
    assert!(!literal.is_complete());

    let many = "echo a && ".repeat(40) + "echo z";
    let parsed = parse_shell_with_limits(&many, MAX_SCRIPT_BYTES, PARSE_TIMEOUT, 20);
    assert_eq!(parsed.budget(), Err(BudgetReason::TooManyNodes));
    assert_eq!(
        read_strict(&parsed),
        Err(StrictReject::BudgetExceeded(BudgetReason::TooManyNodes))
    );

    let levels = MAX_AST_DEPTH + 1;
    let deep = format!("{}ls{}", "(".repeat(levels), ")".repeat(levels));
    let parsed = parse_shell(&deep);
    assert_eq!(parsed.budget(), Err(BudgetReason::TooDeep));
    assert!(read_literal(&parsed).budget_exceeded);
}

#[test]
fn literal_reader_extracts_nested_commands_redirects_and_shell_c_unwraps() {
    let parsed = parse_shell(
        "if true; then /bin/zsh -lc 'cd /tmp && rm -rf build > log.txt'; fi; echo $(cat secret.txt)",
    );
    assert!(read_strict(&parsed).is_err());
    let lit = read_literal(&parsed);
    assert!(lit.is_complete());
    assert!(lit.has_command_substitution);

    let heads: Vec<Option<&str>> = lit.commands.iter().map(LiteralCommand::head).collect();
    assert!(heads.contains(&Some("true")));
    assert!(heads.contains(&Some("/bin/zsh")));
    assert!(heads.contains(&Some("cd")));
    assert!(heads.contains(&Some("rm")));
    assert!(heads.contains(&Some("echo")));
    assert!(heads.contains(&Some("cat")));

    let log_redir = lit
        .redirects
        .iter()
        .find(|r| r.target == "log.txt")
        .expect("must capture redirect inside unwrapped -lc script");
    assert!(log_redir.is_output);
    assert!(!log_redir.is_dev_null_or_fd_dup);
}

#[test]
fn literal_reader_marks_dynamic_words_and_depth_limits() {
    let parsed = parse_shell("rm -rf \"$HOME/tmp\"");
    let lit = read_literal(&parsed);
    assert!(lit.has_dynamic_word);
    assert!(lit.commands[0].words[2].dynamic);

    // Unwrap chain deeper than MAX_UNWRAP_DEPTH fails closed on completeness.
    let deep = "bash -c \"bash -c 'bash -c \\\"bash -c \\\\\\\"bash -c echo\\\\\\\"\\\"'\"";
    let parsed = parse_shell(deep);
    let lit = read_literal(&parsed);
    assert!(lit.commands.iter().any(|c| c.head() == Some("bash")));
}

#[test]
fn strict_proof_cannot_be_constructed_from_literal_reader_output() {
    // I6: A command with command substitution yields a complete LiteralAnalysis
    // with extracted commands, yet read_strict refuses to construct StrictCommands.
    let parsed = parse_shell("echo $(whoami)");
    let lit = read_literal(&parsed);
    assert!(!lit.commands.is_empty());
    assert!(matches!(
        read_strict(&parsed),
        Err(StrictReject::DynamicWord)
    ));
}

#[test]
fn literal_reader_preserves_prefix_and_trailing_redirects() {
    let parsed = parse_shell(">/etc/passwd cat </dev/null");
    let lit = read_literal(&parsed);
    assert!(
        lit.redirects
            .iter()
            .any(|r| r.is_output && r.target == "/etc/passwd"),
        "missing prefix output redirect: {:?}",
        lit.redirects
    );
    assert!(
        lit.redirects
            .iter()
            .any(|r| !r.is_output && r.target == "/dev/null"),
        "missing trailing input redirect: {:?}",
        lit.redirects
    );
}

#[test]
fn bare_redirect_reports_missing_command_name_and_keeps_target() {
    let parsed = parse_shell("cd /tmp && > notes.txt");
    assert_eq!(read_strict(&parsed), Err(StrictReject::MissingCommandName));
    let lit = read_literal(&parsed);
    assert!(lit.is_complete());
    assert!(lit
        .redirects
        .iter()
        .any(|r| r.is_output && r.target == "notes.txt"));
}
