use super::*;

fn policy() -> Policy {
    Policy {
        hidden: vec!["/h/.lucidos/private".into()],
        open_within_hidden: vec!["/h/gw/workspaces".into()],
        read_only: vec!["/h/ws/.lucidos".into()],
        writable_within_read_only: vec!["/h/ws/.lucidos/worktrees".into()],
        ..Policy::default()
    }
}

#[test]
fn each_exception_follows_the_denial_it_carves_into() {
    let text = profile(&policy());
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {text}"))
    };
    let hidden = at("(deny file-read* file-write* (subpath \"/h/.lucidos/private\"))");
    let open = at("(allow file-read* file-write* (subpath \"/h/gw/workspaces\"))");
    let read_only = at("(deny file-write* (subpath \"/h/ws/.lucidos\"))");
    let writable = at("(allow file-write* (subpath \"/h/ws/.lucidos/worktrees\"))");
    assert!(text.starts_with("(version 1)\n(allow default)\n(deny "));
    assert!(hidden < open && open < read_only && read_only < writable);
}

#[test]
fn a_hidden_root_refuses_unix_socket_connects() {
    let text = profile(&policy());
    assert!(text.contains(
        "(deny network-outbound (remote unix-socket (subpath \"/h/.lucidos/private\")))"
    ));
}

#[test]
fn no_policy_lets_a_service_start_a_program() {
    let text = profile(&Policy::default());
    for operation in ["job-creation", "lsopen", "appleevent-send"] {
        assert!(text.contains(&format!("(deny {operation})\n")), "{text}");
        assert!(!text.contains(&format!("(allow {operation}")), "{text}");
    }
}

#[test]
fn a_refused_server_folder_leaves_the_folder_around_it_open() {
    let server = PathBuf::from("/tmp/tmux-501");
    let base = Policy {
        refused_sockets: vec![server.clone()],
        read_only: vec![server],
        ..Policy::default()
    };
    let text = profile(&base.confine_writes(&[]));
    let around = text
        .lines()
        .position(|line| {
            line.starts_with("(allow file-write* ") && line.contains("(subpath \"/tmp\")")
        })
        .unwrap_or_else(|| panic!("no write rule opens /tmp: {text}"));
    let server = text
        .lines()
        .position(|line| line == "(deny file-write* (subpath \"/tmp/tmux-501\"))")
        .unwrap_or_else(|| panic!("no write rule closes the server folder: {text}"));
    assert!(
        text.contains("(deny network-outbound (remote unix-socket (subpath \"/tmp/tmux-501\")))"),
        "{text}"
    );
    assert!(around < server, "{text}");
    assert!(!text.contains("(remote unix-socket (subpath \"/tmp\"))"));
}

#[test]
fn a_verified_socket_connects_inside_a_refused_folder() {
    let text = profile(&Policy {
        refused_sockets: vec!["/tmp/servers".into()],
        connectable_sockets: vec!["/tmp/servers/db".into()],
        ..Policy::default()
    });
    let refused = text.find("(subpath \"/tmp/servers\")").unwrap();
    let verified = text.find("(path-literal \"/tmp/servers/db\")").unwrap();
    assert!(refused < verified, "{text}");
}

#[test]
fn a_refused_entry_covers_no_other_socket() {
    let text = profile(&Policy {
        refused_entries: vec!["/h/vm".into()],
        connectable_sockets: vec!["/h/vm".into()],
        ..Policy::default()
    });
    let rule = |verdict: &str| {
        let rule = "network-outbound (remote unix-socket (path-literal \"/h/vm\")))";
        text.find(&format!("({verdict} {rule}")).unwrap()
    };
    assert!(rule("deny") < rule("allow"), "{text}");
    assert!(!text.contains("(subpath \"/h/vm\")"), "{text}");
}

#[test]
fn a_reserved_port_is_closed_to_listeners_alone() {
    let text = profile(&Policy {
        reserved_ports: vec![5435],
        ..Policy::default()
    });
    assert!(text.contains("(deny network-bind (local tcp \"*:5435\"))\n"));
    assert!(!text.contains("localhost:5435"), "{text}");
}

#[test]
fn a_refused_port_stays_open_on_other_machines() {
    let text = profile(&Policy {
        refused_ports: vec![2375],
        ..Policy::default()
    });
    for rule in [
        "(deny network-outbound (remote tcp \"localhost:2375\"))\n",
        "(deny network-bind (local tcp \"*:2375\"))\n",
    ] {
        assert!(text.contains(rule), "{rule}: {text}");
    }
    assert!(!text.contains("(remote tcp \"*"), "{text}");
}

#[test]
fn a_path_cannot_break_out_of_its_literal() {
    let text = profile(&Policy {
        hidden: vec!["/h/a\"b\\c".into()],
        ..Policy::default()
    });
    assert!(text.contains("(subpath \"/h/a\\\"b\\\\c\")"), "{text}");
}

#[test]
fn every_folder_above_a_fenced_root_is_fixed_in_place() {
    let text = profile(&policy());
    let unlink_lines: Vec<_> = text
        .lines()
        .filter(|line| line.starts_with("(deny file-write-unlink "))
        .collect();
    assert_eq!(unlink_lines.len(), 1, "{text}");
    let line = unlink_lines[0];
    assert!(
        line.starts_with("(deny file-write-unlink (require-any "),
        "{line}"
    );
    for ancestor in ["/h/.lucidos", "/h", "/h/ws"] {
        assert!(
            line.contains(&format!("(literal \"{ancestor}\")")),
            "{ancestor}: {line}"
        );
    }
    assert!(!text.contains("(literal \"/\")"), "{text}");
    assert_eq!(text.matches("(literal \"/h\")").count(), 1, "{text}");

    // Single-ancestor form stays ungrouped.
    let single = profile(&Policy {
        hidden: vec!["/h/secret".into()],
        ..Policy::default()
    });
    assert!(
        single.contains("(deny file-write-unlink (literal \"/h\"))\n"),
        "{single}"
    );
}

#[test]
fn reopened_ancestors_get_only_literal_metadata_once() {
    let text = profile(&Policy {
        hidden: vec![
            "/h/private".into(),
            "/h/private/gateway".into(),
            "/h/token".into(),
        ],
        open_within_hidden: vec!["/h/private/gateway/workspaces".into()],
        ..Policy::default()
    });
    let metadata: Vec<_> = text
        .lines()
        .filter(|line| line.contains("allow file-read-metadata"))
        .collect();
    assert_eq!(
        metadata,
        vec![
            "(allow file-read-metadata (literal \"/h/private/gateway\"))",
            "(allow file-read-metadata (literal \"/h/private\"))",
        ]
    );
    assert!(!text.contains("(allow file-read-data"));
    assert!(!text.contains("(allow file-read-xattr"));
}

#[cfg(unix)]
#[test]
fn resolved_spellings_each_keep_ancestor_metadata() {
    let scratch = tempfile::tempdir().unwrap();
    let real = scratch.path().join("real");
    let alias = scratch.path().join("alias");
    std::fs::create_dir_all(real.join("gateway/workspaces")).unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let policy = Policy {
        hidden: vec![alias.join("gateway")],
        open_within_hidden: vec![alias.join("gateway/workspaces")],
        ..Policy::default()
    }
    .resolved();
    let text = profile(&policy);
    for root in &policy.hidden {
        assert_eq!(
            text.matches(&format!(
                "(allow file-read-metadata (literal {}))",
                quoted(root)
            ))
            .count(),
            1,
            "{text}"
        );
    }
}

#[test]
fn socket_exception_is_literal_and_follows_hidden_denials() {
    let mut policy = policy();
    policy.connectable_sockets = vec!["/h/.lucidos/private/pg/.s.PGSQL.5432".into()];
    let text = profile(&policy);
    let rule = "(allow network-outbound (remote unix-socket (path-literal \"/h/.lucidos/private/pg/.s.PGSQL.5432\")))";
    assert!(text.find(rule).unwrap() > text.find("(deny network-outbound").unwrap());
    assert_eq!(text.matches(".s.PGSQL.5432").count(), 1, "{text}");
}

#[cfg(unix)]
#[test]
fn socket_exceptions_keep_resolved_spellings_without_opening_files() {
    let scratch = tempfile::tempdir().unwrap();
    let real = scratch.path().join("real");
    let alias = scratch.path().join("alias");
    std::fs::create_dir(&real).unwrap();
    let socket = real.join("socket");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let policy = Policy {
        hidden: vec![alias.clone()],
        connectable_sockets: vec![alias.join("socket")],
        ..Policy::default()
    }
    .resolved();
    assert!(policy
        .connectable_sockets
        .contains(&std::fs::canonicalize(socket).unwrap()));
    for socket in &policy.connectable_sockets {
        assert!(policy.hides(socket));
        assert!(profile(&policy).contains(&format!("(path-literal {})", quoted(socket))));
    }
}

#[test]
fn a_folder_opened_read_only_inside_a_hidden_root_is_reopened_then_write_denied() {
    let hidden = Policy {
        hidden: vec!["/h/.lucidos/pi/profiles".into()],
        read_only: vec!["/h/.lucidos/pi".into()],
        ..Policy::default()
    };
    let text = profile(&hidden.open_read_only(Path::new("/h/.lucidos/pi/profiles/own")));
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {text}"))
    };
    let hide = at("(deny file-read* file-write* (subpath \"/h/.lucidos/pi/profiles\"))");
    let open = at("(allow file-read* file-write* (subpath \"/h/.lucidos/pi/profiles/own\"))");
    let read_only = at("(deny file-write* (subpath \"/h/.lucidos/pi/profiles/own\"))");
    assert!(hide < open && open < read_only);
}

#[test]
fn a_folder_opened_writable_inside_a_read_only_root_is_allowed_after_the_deny() {
    let base = Policy {
        read_only: vec!["/h/ws/.lucidos".into()],
        ..Policy::default()
    };
    let text = profile(&base.open_writable(Path::new("/h/ws/.lucidos/frontend-preview")));
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {text}"))
    };
    let read_only = at("(deny file-write* (subpath \"/h/ws/.lucidos\"))");
    let writable = at("(allow file-write* (subpath \"/h/ws/.lucidos/frontend-preview\"))");
    assert!(read_only < writable);
}

#[test]
fn a_folder_opened_writable_cannot_override_a_hidden_root() {
    let base = Policy {
        hidden: vec!["/h/.lucidos/private".into(), "/h/gw".into()],
        open_within_hidden: vec!["/h/gw/workspaces".into()],
        read_only: vec!["/h".into()],
        ..Policy::default()
    };
    let inside_hidden = base.open_writable(Path::new("/h/.lucidos/private/sub"));
    assert!(
        !profile(&inside_hidden).contains("/h/.lucidos/private/sub"),
        "a writable exception inside a hidden root must emit no allow rule"
    );
    let inside_gw = base.open_writable(Path::new("/h/gw/secret"));
    assert!(
        !profile(&inside_gw).contains("/h/gw/secret"),
        "a writable exception outside open_within_hidden must stay hidden"
    );
    let above_hidden = profile(&base.open_writable(Path::new("/h")));
    assert!(
        above_hidden.contains(
            "(allow file-write* (require-all (subpath \"/h\") (require-not (require-any (subpath \"/h/.lucidos/private\") (require-all (subpath \"/h/gw\") (require-not (require-any (subpath \"/h/gw/workspaces\"))))))))"
        ),
        "{above_hidden}"
    );
}

#[test]
fn nested_hidden_root_inside_reopened_folder_is_denied_after_the_reopen() {
    let policy = Policy {
        hidden: vec!["/h/gw".into(), "/h/gw/workspaces/nested-gw".into()],
        open_within_hidden: vec!["/h/gw/workspaces".into()],
        read_only: vec!["/h".into()],
        ..Policy::default()
    }
    .open_writable(Path::new("/h"));
    let text = profile(&policy);
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {text}"))
    };
    let outer_hide = at("(deny file-read* file-write* (subpath \"/h/gw\"))");
    let reopen = at("(allow file-read* file-write* (subpath \"/h/gw/workspaces\"))");
    let nested_hide = at("(deny file-read* file-write* (subpath \"/h/gw/workspaces/nested-gw\"))");
    assert!(outer_hide < reopen && reopen < nested_hide, "{text}");
    assert!(
        text.contains(
            "(allow file-write* (require-all (subpath \"/h\") (require-not (require-any (require-all (subpath \"/h/gw\") (require-not (require-any (require-all (subpath \"/h/gw/workspaces\") (require-not (require-any (subpath \"/h/gw/workspaces/nested-gw\")))))))))))"
        ),
        "{text}"
    );
}

#[test]
fn write_rules_group_contiguous_depth_and_verdict_and_preserve_ordering() {
    let policy = Policy {
        read_only: vec![
            "/h/a/.lucidos".into(),
            "/h/b/.lucidos".into(),
            "/h/deep/c/.lucidos".into(),
        ],
        writable_within_read_only: vec![
            "/h/a/.lucidos/tmp".into(),
            "/h/a/.lucidos/runtime".into(),
            "/h/deep/c/.lucidos/worktrees".into(),
        ],
        ..Policy::default()
    };
    let text = profile(&policy);
    let write_lines: Vec<_> = text
        .lines()
        .filter(|line| line.contains(" file-write* "))
        .collect();
    assert_eq!(
        write_lines,
        vec![
            "(deny file-write* (require-any (subpath \"/h/a/.lucidos\") (subpath \"/h/b/.lucidos\")))",
            "(deny file-write* (subpath \"/h/deep/c/.lucidos\"))",
            "(allow file-write* (require-any (subpath \"/h/a/.lucidos/tmp\") (subpath \"/h/a/.lucidos/runtime\")))",
            "(allow file-write* (subpath \"/h/deep/c/.lucidos/worktrees\"))",
        ]
    );
}

#[test]
fn two_hundred_workspace_policy_emits_compact_grouped_profile() {
    let data = [PathBuf::from("/h/gateway")];
    let active = PathBuf::from("/h/workspaces/active");
    let mut workspaces = vec![active.clone()];
    workspaces.extend((0..200).map(|i| PathBuf::from(format!("/h/workspaces/ws-{i}"))));
    let writable = [
        ".lucidos/worktrees",
        ".lucidos/pi-sessions",
        ".lucidos/copilot-sessions",
        ".lucidos/runtime",
        ".lucidos/tmp",
        ".lucidos/exhaust",
        ".lucidos/staging",
    ];
    let policy = Policy::for_topology_with_active(&data, &active, &workspaces, &writable);
    let text = profile(&policy);
    let rule_count = text
        .lines()
        .filter(|line| line.starts_with("(deny ") || line.starts_with("(allow "))
        .count();
    // (allow default) + 2 hidden rules + 1 grouped read_only deny + 1 grouped writable allow + 1 grouped unlink deny
    assert!(
        rule_count <= 10,
        "expected compact grouped profile, got {rule_count} rules:\n{text}"
    );
}
