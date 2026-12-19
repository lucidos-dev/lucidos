//! INVARIANT: Mail HTTP routes run against a disposable IMAP server, never a
//! live mailbox.
use crate::support::{base_url, db_url, unique_marker, user_client};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct FakeMailbox {
    commands: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeMailbox {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn post(action: &str, body: Value) -> reqwest::Response {
    user_client()
        .await
        .post(format!("{}/api/v1/email/mail/{action}", base_url()))
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn mailbox_http_preserves_scope_flags_and_secret_boundary() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let captured = commands.clone();
    let task = tokio::spawn(async move {
        let mut seen = false;
        while let Ok((mut socket, _)) = listener.accept().await {
            socket.write_all(b"* OK fake mailbox\r\n").await.unwrap();
            let (read, mut write) = socket.split();
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let (tag, command) = line.split_once(' ').unwrap();
                captured.lock().unwrap().push(command.to_string());
                let reply = if command.starts_with("CAPABILITY") {
                    "* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n".to_string()
                } else if command.starts_with("EXAMINE") || command.starts_with("SELECT") {
                    "* 1 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n* OK [UIDNEXT 43] next\r\n".into()
                } else if command.starts_with("UID SEARCH") {
                    "* SEARCH 42\r\n".into()
                } else if command.starts_with("UID FETCH") {
                    let uid_set = command.split_whitespace().nth(2).unwrap();
                    let header_only = command.contains("BODY.PEEK[HEADER]");
                    let headers = "Message-ID: <fixture@example.com>\r\nSubject: Fixture\r\n\r\n";
                    let raw =
                        "Message-ID: <fixture@example.com>\r\nSubject: Fixture\r\n\r\nBody\r\n";
                    let mut out = String::new();
                    for (idx, uid) in uid_set.split(',').enumerate() {
                        if header_only {
                            out.push_str(&format!(
                                "* {} FETCH (UID {uid} BODY[HEADER]<0> {{{}}}\r\n{headers})\r\n",
                                idx + 1,
                                headers.len()
                            ));
                        } else {
                            out.push_str(&format!(
                                "* {} FETCH (UID {uid} FLAGS ({}) INTERNALDATE \"12-Nov-2026 10:11:12 +0000\" BODY[] {{{}}}\r\n{raw})\r\n",
                                idx + 1,
                                if seen { "\\Seen" } else { "" },
                                raw.len()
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
                if write
                    .write_all(format!("{reply}{tag} OK done\r\n").as_bytes())
                    .await
                    .is_err()
                    || command.starts_with("LOGOUT")
                {
                    break;
                }
            }
        }
    });
    let server = FakeMailbox { commands, task };
    let name = unique_marker("e2e-mailbox");
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    sqlx::query("INSERT INTO email_accounts (name, email_address, imap_host, imap_port, smtp_host, smtp_port, username, use_tls, require_send_confirmation) VALUES ($1, 'fixture@example.com', '127.0.0.1', $2, '127.0.0.1', $2, 'fixture@example.com', false, true)")
        .bind(&name).bind(i32::from(port)).execute(&pool).await.unwrap();
    let owner = user_client().await;
    let created = owner.post(format!("{}/api/v1/credentials", base_url()))
        .json(&json!({"service_name":name,"auth_type":"email_password","base_urls":["smtp://127.0.0.1"],
            "auth_value":"e2e-mailbox-password-canary",
            "email":{"email_address":"fixture@example.com","username":"fixture@example.com",
                "imap_host":"127.0.0.1","imap_port":port,"smtp_host":"127.0.0.1",
                "smtp_port":port,"use_tls":false,"require_send_confirmation":true}}))
        .send().await.unwrap();
    assert_eq!(created.status(), 200);
    let created: Value = created.json().await.unwrap();
    assert_eq!(created["success"], true, "{created}");
    let identity = json!({"kind":"uid","uid":42,"uid_validity":7});
    let request = json!({"account":name,"folder":"INBOX","message":identity});
    let read = post("read", request.clone()).await;
    assert_eq!(read.status(), 200);
    let body: Value = read.json().await.unwrap();
    assert_eq!(body["uid_validity"], 7);
    assert_eq!(body["message"]["subject"], "Fixture");
    assert_eq!(body["message"]["flags"], json!([]));
    assert!(body["message"]["raw_base64"].is_string());
    assert!(!body.to_string().contains("e2e-mailbox-password-canary"));
    assert_eq!(post("seen", request.clone()).await.status(), 200);
    assert_eq!(post("unread", request.clone()).await.status(), 200);
    let mut stale = request.clone();
    stale["message"]["uid_validity"] = 6.into();
    assert_eq!(post("trash", stale).await.status(), 400);
    let mut moved = request.clone();
    moved["destination"] = "Archive".into();
    assert_eq!(post("archive", moved).await.status(), 200);
    for key in ["host", "password", "token", "credential", "action"] {
        let mut invalid = request.clone();
        invalid[key] = "untrusted".into();
        assert_eq!(post("read", invalid).await.status(), 400, "{key}");
    }
    let draft = post(
        "send",
        json!({"account":name,"to":["recipient@example.com"],
        "subject":"Fixture","body":"Never delivered"}),
    )
    .await;
    assert_eq!(
        draft.status(),
        400,
        "a device has no source thread for a send form"
    );
    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT payload->'data' FROM events WHERE event_type = 'EmailMailboxChanged' AND payload->'data'->>'account' = $1"
    ).bind(&name).fetch_all(&pool).await.unwrap();
    assert_eq!(events.len(), 3, "only successful mutations emit");
    assert!(events.iter().all(|e| !e["actor"].is_null()));
    assert!(!json!(events)
        .to_string()
        .contains("e2e-mailbox-password-canary"));
    {
        let commands = server.commands.lock().unwrap();
        assert!(commands
            .iter()
            .any(|c| c.starts_with("LOGIN") && c.contains("e2e-mailbox-password-canary")));
        assert!(commands.iter().any(|c| c.starts_with("EXAMINE")));
        assert!(commands
            .iter()
            .filter(|c| c.starts_with("UID FETCH"))
            .all(|c| c.contains("BODY.PEEK")));
        assert_eq!(
            commands
                .iter()
                .filter(|c| c.starts_with("UID STORE"))
                .count(),
            2
        );
        assert_eq!(
            commands
                .iter()
                .filter(|c| c.starts_with("UID MOVE"))
                .count(),
            1
        );
        assert!(!commands.iter().any(|c| c == "EXPUNGE"));
    }
    let credentials: Value = owner
        .get(format!("{}/api/v1/credentials", base_url()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = credentials["credentials"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["service_name"] == name)
        .unwrap()["id"]
        .as_str()
        .unwrap();
    assert_eq!(
        owner
            .delete(format!("{}/api/v1/credentials?id={id}", base_url()))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    sqlx::query("DELETE FROM email_accounts WHERE name = $1")
        .bind(name)
        .execute(&pool)
        .await
        .unwrap();
}
