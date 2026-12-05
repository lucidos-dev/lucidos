//! INVARIANT: Typed script command adapter. Authentication resolves only
//! through `MailboxRequest`, and script sends stop at owner confirmation.
use super::mailbox::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailSendDraft {
    pub account: String,
    pub to: Vec<String>,
    pub subject: String,
    pub body: String,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    pub reply_to_message_id: Option<String>,
    #[serde(default)]
    pub attachments: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub enum MailCommand {
    Folders {
        account: String,
    },
    Folder {
        account: String,
        folder: String,
    },
    Sync {
        account: String,
        folder: String,
        limit: Option<u32>,
        before_uid: Option<u32>,
        uid_validity: Option<u32>,
        search: Option<String>,
    },
    Find {
        account: String,
        folder: String,
        search: String,
        limit: Option<u32>,
        before_uid: Option<u32>,
        uid_validity: Option<u32>,
    },
    Read {
        account: String,
        folder: String,
        message: MailboxMessageRef,
    },
    Attachment {
        account: String,
        folder: String,
        message: MailboxMessageRef,
        index: usize,
    },
    Seen {
        account: String,
        folder: String,
        message: MailboxMessageRef,
    },
    Unread {
        account: String,
        folder: String,
        message: MailboxMessageRef,
    },
    Archive {
        account: String,
        folder: String,
        message: MailboxMessageRef,
        destination: Option<String>,
    },
    Trash {
        account: String,
        folder: String,
        message: MailboxMessageRef,
        destination: Option<String>,
    },
    Restore {
        account: String,
        folder: String,
        message: MailboxMessageRef,
    },
}

impl From<MailCommand> for MailboxRequest {
    fn from(command: MailCommand) -> Self {
        use MailCommand::*;
        let (account, operation) = match command {
            Folders { account } => (account, MailboxOperation::Folders {}),
            Folder { account, folder } => (account, MailboxOperation::Status { folder }),
            Sync {
                account,
                folder,
                limit,
                before_uid,
                uid_validity,
                search,
            } => (
                account,
                MailboxOperation::List {
                    folder,
                    limit,
                    before_uid,
                    uid_validity,
                    search,
                },
            ),
            Find {
                account,
                folder,
                limit,
                before_uid,
                uid_validity,
                search,
            } => (
                account,
                MailboxOperation::List {
                    folder,
                    limit,
                    before_uid,
                    uid_validity,
                    search: Some(search),
                },
            ),
            Read {
                account,
                folder,
                message,
            } => (account, MailboxOperation::Read { folder, message }),
            Attachment {
                account,
                folder,
                message,
                index,
            } => (
                account,
                MailboxOperation::Attachment {
                    folder,
                    message,
                    index,
                },
            ),
            Seen {
                account,
                folder,
                message,
            } => (
                account,
                MailboxOperation::SetSeen {
                    folder,
                    message,
                    seen: true,
                },
            ),
            Unread {
                account,
                folder,
                message,
            } => (
                account,
                MailboxOperation::SetSeen {
                    folder,
                    message,
                    seen: false,
                },
            ),
            Archive {
                account,
                folder,
                message,
                destination,
            } => (
                account,
                MailboxOperation::Move {
                    folder,
                    message,
                    destination: destination
                        .map(|name| MailboxDestination::Folder { name })
                        .unwrap_or(MailboxDestination::Archive {}),
                },
            ),
            Trash {
                account,
                folder,
                message,
                destination,
            } => (
                account,
                MailboxOperation::Move {
                    folder,
                    message,
                    destination: destination
                        .map(|name| MailboxDestination::Folder { name })
                        .unwrap_or(MailboxDestination::Trash {}),
                },
            ),
            Restore {
                account,
                folder,
                message,
            } => (
                account,
                MailboxOperation::Move {
                    folder,
                    message,
                    destination: MailboxDestination::Inbox {},
                },
            ),
        };
        Self { account, operation }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn commands_preserve_identity_and_scope() {
        for (action, expected) in [
            ("archive", "archive"),
            ("trash", "trash"),
            ("restore", "inbox"),
        ] {
            let command: MailCommand = serde_json::from_value(json!({"action":action,"account":"demo","folder":"旅行", "message":{"kind":"uid","uid":42,"uid_validity":7}})).unwrap();
            let request = serde_json::to_value(MailboxRequest::from(command)).unwrap();
            assert_eq!(request["operation"]["folder"], "旅行");
            assert_eq!(
                request["operation"]["message"],
                json!({"kind":"uid","uid":42,"uid_validity":7})
            );
            assert_eq!(request["operation"]["destination"]["kind"], expected);
        }
    }

    #[test]
    fn strict_commands_refuse_raw_auth_and_unscoped_identity() {
        for action in [
            "folders",
            "folder",
            "sync",
            "find",
            "read",
            "seen",
            "unread",
            "archive",
            "trash",
            "restore",
            "attachment",
        ] {
            let mut base = json!({"action":action,"account":"demo"});
            if action != "folders" {
                base["folder"] = "INBOX".into();
            }
            if action == "find" {
                base["search"] = "ALL".into();
            }
            if [
                "read",
                "seen",
                "unread",
                "archive",
                "trash",
                "restore",
                "attachment",
            ]
            .contains(&action)
            {
                base["message"] = json!({"kind":"uid","uid":1,"uid_validity":7});
            }
            if action == "attachment" {
                base["index"] = 0.into();
            }
            assert!(
                serde_json::from_value::<MailCommand>(base.clone()).is_ok(),
                "{action}"
            );
            for key in ["host", "password", "token", "imap_host", "credential"] {
                let mut raw = base.clone();
                raw[key] = "override".into();
                assert!(
                    serde_json::from_value::<MailCommand>(raw).is_err(),
                    "{action}/{key}"
                );
            }
            if base.get("message").is_some() {
                base["message"]
                    .as_object_mut()
                    .unwrap()
                    .remove("uid_validity");
                assert!(serde_json::from_value::<MailCommand>(base).is_err());
            }
        }
    }
}
