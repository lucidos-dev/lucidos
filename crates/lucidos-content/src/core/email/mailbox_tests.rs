use super::*;

#[test]
fn folders_round_trip_modified_utf7() {
    for name in ["INBOX", "A&B", "旅行/受信", "Arkiv/Blåbær", "📬"] {
        assert_eq!(decode_folder(&encode_folder(name)).unwrap(), name);
    }
    assert_eq!(encode_folder("台北/日本語"), "&U,BTFw-/&ZeVnLIqe-");
    assert!(decode_folder("&broken").is_err());
}

#[test]
fn requests_cannot_override_auth_or_endpoint_or_send() {
    let base = serde_json::json!({"account":"demo", "operation":{"action":"folders"}});
    for field in ["host", "password", "token", "credential", "imap_host"] {
        let mut value = base.clone();
        value[field] = "untrusted".into();
        assert!(serde_json::from_value::<MailboxRequest>(value).is_err());
        let mut value = base.clone();
        value["operation"][field] = "untrusted".into();
        assert!(serde_json::from_value::<MailboxRequest>(value).is_err());
    }
    assert!(serde_json::from_value::<MailboxRequest>(serde_json::json!({
        "account":"demo", "operation":{"action":"send"}
    }))
    .is_err());
    for kind in ["archive", "trash", "inbox"] {
        assert!(serde_json::from_value::<MailboxRequest>(serde_json::json!({
            "account":"demo", "operation":{"action":"move", "folder":"INBOX",
                "message":{"kind":"uid", "uid":42,"uid_validity":7},
                "destination":{"kind":kind,"host":"untrusted"}}
        }))
        .is_err());
    }
}

struct Server {
    account: EmailAccount,
    commands: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn server(capabilities: &'static str, ids: &'static str) -> Server {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let account = super::super::tests::plain_tcp_test_account(
        i32::from(listener.local_addr().unwrap().port()),
        587,
    );
    let commands = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = commands.clone();
    let task = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let captured = captured.clone();
            tokio::spawn(async move {
                let (read, mut write) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                write.write_all(b"* OK test\r\n").await.unwrap();
                let mut seen = false;
                while let Ok(Some(line)) = lines.next_line().await {
                    let (tag, command) = line.split_once(' ').unwrap();
                    captured.lock().unwrap().push(command.to_string());
                    if capabilities == "AUTH-ERROR"
                        && (command.starts_with("LOGIN") || command.starts_with("AUTHENTICATE"))
                    {
                        write
                            .write_all(
                                format!("{tag} NO canary-password canary-oauth\r\n").as_bytes(),
                            )
                            .await
                            .unwrap();
                        continue;
                    }
                    let reply = if command.starts_with("CAPABILITY") {
                        format!("* CAPABILITY IMAP4rev1 {capabilities}\r\n")
                    } else if command.starts_with("SELECT") || command.starts_with("EXAMINE") {
                        "* 2 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n".to_string()
                    } else if command.starts_with("LIST") {
                        "* LIST (\\Archive) \"/\" \"&U,BTFw-/&ZeVnLIqe-\"\r\n".to_string()
                    } else if command.starts_with("UID SEARCH") {
                        format!("* SEARCH {ids}\r\n")
                    } else if command.starts_with("UID FETCH") {
                        let uid_set = command.split_whitespace().nth(2).unwrap();
                        let header_only = command.contains("BODY.PEEK[HEADER]");
                        let mut out = String::new();
                        for (idx, uid) in uid_set.split(',').enumerate() {
                            if capabilities == "VANISH-43" && uid == "43" {
                                continue;
                            }
                            if capabilities == "UNSOLICITED-FLAGS" {
                                out.push_str(&format!(
                                    "* {} FETCH (UID {uid} FLAGS (\\Seen))\r\n",
                                    idx + 1
                                ));
                            }
                            let (headers, raw): (&[u8], &[u8]) = if uid == "43" {
                                (
                                    b"Message-ID: <stable@example.com>\r\nFrom: =?UTF-8?B?Q2Fmw6k=?= <cafe@example.com>\r\nSubject: =?UTF-8?B?QmzDpWLDpnI=?=\r\n\r\n",
                                    b"Message-ID: <stable@example.com>\r\nFrom: =?UTF-8?B?Q2Fmw6k=?= <cafe@example.com>\r\nSubject: =?UTF-8?B?QmzDpWLDpnI=?=\r\n\r\nNordic berries\r\n",
                                )
                            } else {
                                (
                                    b"Message-ID: <stable@example.com>\r\nSubject: Example\r\n\r\n",
                                    b"Message-ID: <stable@example.com>\r\nSubject: Example\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nBody\r\n--x\r\nContent-Type: text/plain; name=notes.txt\r\nContent-Disposition: attachment; filename=notes.txt\r\n\r\nAttachment\r\n--x--\r\n",
                                )
                            };
                            if header_only {
                                out.push_str(&format!(
                                    "* {} FETCH (UID {uid} BODY[HEADER]<0> {{{}}}\r\n{})\r\n",
                                    idx + 1,
                                    headers.len(),
                                    String::from_utf8_lossy(headers)
                                ));
                            } else {
                                out.push_str(&format!(
                                    "* {} FETCH (UID {uid} FLAGS ({}) INTERNALDATE \"12-Nov-2026 10:11:12 +0000\" BODY[]<0> {{{}}}\r\n{})\r\n",
                                    idx + 1,
                                    if seen { "\\Seen" } else { "" },
                                    raw.len(),
                                    String::from_utf8_lossy(raw)
                                ));
                            }
                        }
                        out
                    } else if command.starts_with("UID STORE") {
                        seen = command.contains("+FLAGS.SILENT (\\Seen)");
                        String::new()
                    } else {
                        String::new()
                    };
                    let response = format!("{reply}{tag} OK done\r\n");
                    if write.write_all(response.as_bytes()).await.is_err() {
                        return;
                    }
                    if command.starts_with("LOGOUT") {
                        return;
                    }
                }
            });
        }
    });
    Server {
        account,
        commands,
        task,
    }
}

fn uid(validity: u32) -> MailboxMessageRef {
    MailboxMessageRef::Uid {
        uid: 42,
        uid_validity: validity,
    }
}

async fn execute(
    server: &Server,
    operation: MailboxOperation,
) -> Result<serde_json::Value, BoxError> {
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        EmailClient::mailbox(&server.account, &operation, None),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn stale_uid_validity_and_ambiguous_message_ids_never_mutate() {
    let server = server("MOVE UIDPLUS", "42 43").await;
    for message in [
        uid(6),
        MailboxMessageRef::MessageId {
            message_id: "<stable@example.com>".into(),
        },
    ] {
        assert!(execute(
            &server,
            MailboxOperation::SetSeen {
                folder: "INBOX".into(),
                message,
                seen: true,
            }
        )
        .await
        .is_err());
    }
    assert!(!server
        .commands
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.starts_with("UID STORE")));
}

#[tokio::test]
async fn reads_peek_and_unicode_folders_use_the_wire_encoding() {
    let server = server("MOVE", "42").await;
    let folders = execute(&server, MailboxOperation::Folders {})
        .await
        .unwrap();
    assert_eq!(folders["folders"][0]["name"], "台北/日本語");
    let result = execute(
        &server,
        MailboxOperation::Read {
            folder: "台北/日本語".into(),
            message: uid(7),
        },
    )
    .await
    .unwrap();
    assert_eq!(result["message"]["message_id"], "stable@example.com");
    let raw = base64::engine::general_purpose::STANDARD
        .decode(result["message"]["raw_base64"].as_str().unwrap())
        .unwrap();
    assert!(raw.starts_with(b"Message-ID: <stable@example.com>\r\n"));
    assert!(raw.ends_with(b"--x--\r\n"));
    assert_eq!(
        result["message"]["internal_date"],
        "2026-11-12T10:11:12+00:00"
    );
    let commands = server.commands.lock().unwrap();
    assert!(commands
        .iter()
        .any(|c| c.starts_with("EXAMINE \"&U,BTFw-/&ZeVnLIqe-\"")));
    assert!(commands.iter().any(|c| c.contains("BODY.PEEK[]")));
    assert!(!commands
        .iter()
        .any(|c| c.starts_with("SELECT") || c.starts_with("UID STORE")));
}

#[tokio::test]
async fn move_fallback_never_expunge_unrelated_deleted_messages() {
    for (caps, move_command) in [("MOVE UIDPLUS", true), ("UIDPLUS", false), ("", false)] {
        let server = server(caps, "42").await;
        let result = execute(
            &server,
            MailboxOperation::Move {
                folder: "INBOX".into(),
                message: uid(7),
                destination: MailboxDestination::Archive {},
            },
        )
        .await;
        let commands = server.commands.lock().unwrap();
        if caps.is_empty() {
            assert!(result.is_err());
            assert!(!commands
                .iter()
                .any(|c| c.starts_with("UID COPY") || c.starts_with("UID STORE")));
        } else {
            assert!(result.is_ok(), "{result:?}");
            assert_eq!(
                commands.iter().any(|c| c.starts_with("UID MOVE 42")),
                move_command
            );
            if !move_command {
                let copy = commands
                    .iter()
                    .position(|c| c.starts_with("UID COPY 42"))
                    .unwrap();
                let delete = commands
                    .iter()
                    .position(|c| c.starts_with("UID STORE 42 +FLAGS.SILENT (\\Deleted)"))
                    .unwrap();
                assert!(copy < delete);
                assert!(commands.iter().any(|c| c == "UID EXPUNGE 42"));
            }
        }
        assert!(!commands.iter().any(|c| c == "EXPUNGE" || c == "CLOSE"));
    }
}

#[tokio::test]
async fn copy_fallback_quotes_destination_folder() {
    for (name, wire) in [
        ("Project Archive", "\"Project Archive\""),
        ("A\\B\"C", "\"A\\\\B\\\"C\""),
    ] {
        let server = server("UIDPLUS", "42").await;
        execute(
            &server,
            MailboxOperation::Move {
                folder: "INBOX".into(),
                message: uid(7),
                destination: MailboxDestination::Folder { name: name.into() },
            },
        )
        .await
        .unwrap();
        assert!(server
            .commands
            .lock()
            .unwrap()
            .contains(&format!("UID COPY 42 {wire}")));
    }
}

#[tokio::test]
async fn list_is_paginated_and_read_unread_are_verified() {
    let server = server("MOVE", "41 42 43").await;
    let result = execute(
        &server,
        MailboxOperation::List {
            folder: "INBOX".into(),
            limit: Some(1),
            before_uid: None,
            uid_validity: None,
            search: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(result["messages"][0]["uid"], 43);
    assert_eq!(result["next_before_uid"], 43);
    assert!(result["messages"][0].get("body").is_none());
    assert!(execute(
        &server,
        MailboxOperation::List {
            folder: "INBOX".into(),
            limit: Some(1),
            before_uid: Some(43),
            uid_validity: None,
            search: None,
        }
    )
    .await
    .is_err());
    for seen in [true, false] {
        let result = execute(
            &server,
            MailboxOperation::SetSeen {
                folder: "INBOX".into(),
                message: uid(7),
                seen,
            },
        )
        .await
        .unwrap();
        assert_eq!(result["seen"], seen);
    }
}

#[tokio::test]
async fn authentication_errors_cannot_echo_passwords_or_oauth_tokens() {
    let mut server = server("AUTH-ERROR", "42").await;
    server.account.password = MailPassword::Saved("canary-password".into());
    for token in [None, Some("canary-oauth")] {
        let error = EmailClient::mailbox(&server.account, &MailboxOperation::Folders {}, token)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("authentication failed"));
        assert!(!error.contains("canary"));
    }
}

#[tokio::test]
async fn injected_search_never_reaches_the_server() {
    let server = server("MOVE", "42").await;
    assert!(execute(
        &server,
        MailboxOperation::List {
            folder: "INBOX".into(),
            limit: None,
            before_uid: None,
            uid_validity: None,
            search: Some("ALL\r\nA1 EXPUNGE".into()),
        }
    )
    .await
    .is_err());
    assert!(!server
        .commands
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.contains("EXPUNGE") || c.starts_with("UID SEARCH")));
}

#[tokio::test]
async fn attachments_and_explicit_trash_restore_preserve_scope() {
    let server = server("MOVE", "42").await;
    let attachment = execute(
        &server,
        MailboxOperation::Attachment {
            folder: "Projects".into(),
            message: uid(7),
            index: 0,
        },
    )
    .await
    .unwrap();
    assert_eq!(attachment["attachment"]["filename"], "notes.txt");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(attachment["attachment"]["base64"].as_str().unwrap())
        .unwrap();
    assert!(String::from_utf8(bytes).unwrap().contains("Attachment"));
    for (source, destination) in [
        (
            "INBOX",
            MailboxDestination::Folder {
                name: "Trash".into(),
            },
        ),
        ("Trash", MailboxDestination::Inbox {}),
    ] {
        let result = execute(
            &server,
            MailboxOperation::Move {
                folder: source.into(),
                message: uid(7),
                destination,
            },
        )
        .await
        .unwrap();
        assert_eq!(result["folder"], source);
    }
    let commands = server.commands.lock().unwrap();
    assert!(commands.iter().any(|c| c == "UID MOVE 42 \"Trash\""));
    assert!(commands.iter().any(|c| c == "SELECT \"Trash\""));
    assert!(commands.iter().any(|c| c == "UID MOVE 42 \"INBOX\""));
    assert!(!commands.iter().any(|c| c.starts_with("UID STORE")));
}

#[tokio::test]
async fn shared_service_uses_only_the_configured_account_and_never_serializes_auth() {
    use crate::test_support::{seed_credential, setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let server = server("MOVE", "42").await;
    let request = MailboxRequest {
        account: "demo".into(),
        operation: MailboxOperation::Folders {},
    };
    assert!(request
        .execute(&pool)
        .await
        .unwrap_err()
        .to_string()
        .contains("not configured"));
    assert!(server.commands.lock().unwrap().is_empty());
    EmailStore::upsert(
        &pool,
        "demo",
        "me@example.com",
        "127.0.0.1",
        server.account.imap_port,
        "127.0.0.1",
        587,
        "me@example.com",
        false,
        true,
    )
    .await
    .unwrap();
    seed_credential(
        &pool,
        "demo",
        "",
        crate::core::AuthType::EmailPassword,
        "canary-password",
    )
    .await;
    let result = request.execute(&pool).await.unwrap();
    assert!(!result.to_string().contains("canary-password"));
    assert!(server
        .commands
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.contains("canary-password")));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn script_command_adapter_preserves_scope_through_imap() {
    use super::super::mail_command::MailCommand;
    let server = server("MOVE UIDPLUS", "42").await;
    for (action, extra) in [
        ("sync", json!({"limit":1})),
        (
            "read",
            json!({"message":{"kind":"uid","uid":42,"uid_validity":7}}),
        ),
        (
            "unread",
            json!({"message":{"kind":"message-id","message_id":"stable@example.com"}}),
        ),
        (
            "archive",
            json!({"message":{"kind":"uid","uid":42,"uid_validity":7},"destination":"台北/日本語"}),
        ),
        (
            "restore",
            json!({"message":{"kind":"uid","uid":42,"uid_validity":7}}),
        ),
    ] {
        let folder = if action == "restore" {
            "Archive"
        } else {
            "INBOX"
        };
        let mut request = json!({"action":action,"account":"demo","folder":folder});
        request
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let command: MailCommand = serde_json::from_value(request).unwrap();
        let request = MailboxRequest::from(command);
        let result = execute(&server, request.operation).await.unwrap();
        assert_eq!(result["folder"], folder);
        assert_eq!(result["uid_validity"], 7);
    }
    let commands = server.commands.lock().unwrap();
    assert!(commands
        .iter()
        .any(|c| c.starts_with("UID MOVE 42 \"&U,BTFw-/&ZeVnLIqe-\"")));
    assert!(commands
        .iter()
        .any(|c| c.starts_with("UID MOVE 42 \"INBOX\"")));
    assert!(!commands.iter().any(|c| c == "EXPUNGE" || c == "CLOSE"));
}

#[tokio::test]
async fn list_batches_fetches_skips_vanished_uids_and_handles_empty_and_non_ascii_search() {
    let srv = server("MOVE", "42 43").await;
    let result = execute(
        &srv,
        MailboxOperation::List {
            folder: "INBOX".into(),
            limit: Some(10),
            before_uid: None,
            uid_validity: None,
            search: Some("   ".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(result["messages"].as_array().unwrap().len(), 2);
    assert_eq!(result["messages"][0]["uid"], 43);
    assert_eq!(result["messages"][1]["uid"], 42);
    {
        let commands = srv.commands.lock().unwrap();
        assert!(commands.iter().any(|c| c == "UID SEARCH UNDELETED"));
        let fetches: Vec<_> = commands
            .iter()
            .filter(|c| c.starts_with("UID FETCH"))
            .collect();
        assert_eq!(fetches.len(), 1, "list must batch UID FETCH: {fetches:?}");
        assert!(fetches[0].starts_with("UID FETCH 43,42 "));
    }

    let non_ascii = execute(
        &srv,
        MailboxOperation::List {
            folder: "INBOX".into(),
            limit: Some(10),
            before_uid: None,
            uid_validity: None,
            search: Some("SUBJECT \"Blåbær\"".into()),
        },
    )
    .await
    .unwrap();
    let matches = non_ascii["messages"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["uid"], 43);
    assert!(
        !srv.commands
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains("Blbr")),
        "non-ASCII search must never send mangled substrings to IMAP"
    );

    let non_ascii_with_since = execute(
        &srv,
        MailboxOperation::List {
            folder: "INBOX".into(),
            limit: Some(10),
            before_uid: None,
            uid_validity: None,
            search: Some("SUBJECT \"Blåbær\" SINCE 25-Feb-2026".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        non_ascii_with_since["messages"].as_array().unwrap().len(),
        1
    );
    assert!(srv
        .commands
        .lock()
        .unwrap()
        .iter()
        .any(|c| c == "UID SEARCH SINCE 25-Feb-2026"));

    let unsolicited = server("UNSOLICITED-FLAGS", "42 43").await;
    let page_with_unsolicited = execute(
        &unsolicited,
        MailboxOperation::List {
            folder: "INBOX".into(),
            limit: Some(10),
            before_uid: None,
            uid_validity: None,
            search: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        page_with_unsolicited["messages"].as_array().unwrap().len(),
        2
    );
    let unsolicited_single = server("UNSOLICITED-FLAGS", "42").await;
    let resolved = execute(
        &unsolicited_single,
        MailboxOperation::SetSeen {
            folder: "INBOX".into(),
            message: MailboxMessageRef::MessageId {
                message_id: "<stable@example.com>".into(),
            },
            seen: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(resolved["uid"], 42);

    let vanished = server("VANISH-43", "42 43").await;
    let page = execute(
        &vanished,
        MailboxOperation::List {
            folder: "INBOX".into(),
            limit: Some(10),
            before_uid: None,
            uid_validity: None,
            search: None,
        },
    )
    .await
    .unwrap();
    let surviving = page["messages"].as_array().unwrap();
    assert_eq!(surviving.len(), 1);
    assert_eq!(surviving[0]["uid"], 42);
}

#[tokio::test]
async fn message_id_resolution_fetches_headers_only() {
    let server = server("MOVE", "42").await;
    let result = execute(
        &server,
        MailboxOperation::SetSeen {
            folder: "INBOX".into(),
            message: MailboxMessageRef::MessageId {
                message_id: "<stable@example.com>".into(),
            },
            seen: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(result["uid"], 42);
    let commands = server.commands.lock().unwrap();
    let header_fetch = commands
        .iter()
        .position(|c| c.contains("UID FETCH 42 (UID BODY.PEEK[HEADER]<0."))
        .expect("Message-ID resolution must fetch headers only");
    let store = commands
        .iter()
        .position(|c| c.starts_with("UID STORE 42 "))
        .expect("UID STORE ran");
    assert!(header_fetch < store);
}
