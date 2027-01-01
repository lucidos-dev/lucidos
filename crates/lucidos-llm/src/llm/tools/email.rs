use crate::llm::provider::ToolDefinition;
use crate::llm::tool_names as tn;
use serde_json::json;

pub(super) fn configure_email_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: tn::CONFIGURE_EMAIL.to_string(),
            description: "Configure an email account for sending and reading. web_search the provider's IMAP and SMTP host and port first.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Account label (e.g. 'Gmail')."
                    },
                    "email_address": {
                        "type": "string",
                        "description": "Email address."
                    },
                    "imap_host": {
                        "type": "string",
                        "description": "IMAP hostname."
                    },
                    "imap_port": {
                        "type": "integer",
                        "description": "IMAP port (default 993 for TLS)."
                    },
                    "smtp_host": {
                        "type": "string",
                        "description": "SMTP hostname."
                    },
                    "smtp_port": {
                        "type": "integer",
                        "description": "SMTP port (default 587 for STARTTLS)."
                    },
                    "username": {
                        "type": "string",
                        "description": "Login username (defaults to email_address)."
                    },
                    "use_tls": {
                        "type": "boolean",
                        "description": "Use TLS (default true)."
                    },
                    "require_send_confirmation": {
                        "type": "boolean",
                        "description": "true requires confirmation. Only the user turns it off."
                    },
                    "use_oauth": {
                        "type": "string",
                        "description": "Connection from connect_oauth_account, for XOAUTH2 in place of a password. Links only a Google or Microsoft token, to that issuer's mail hosts over TLS."
                    }
                },
                "required": ["name", "email_address", "imap_host", "smtp_host"]
            }),
        },
    ]
}

pub(super) fn mailbox_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: tn::SEND_EMAIL.to_string(),
            description: "Send an email. If the account requires confirmation the user sees a preview and must approve first.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "to": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Recipient addresses."
                    },
                    "subject": {
                        "type": "string",
                        "description": "Subject line."
                    },
                    "body": {
                        "type": "string",
                        "description": "Body, plain text."
                    },
                    "cc": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "CC recipients."
                    },
                    "bcc": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "BCC recipients."
                    },
                    "reply_to_message_id": {
                        "type": "string",
                        "description": "Message-ID to reply to, for threading."
                    },
                    "account": {
                        "type": "string",
                        "description": "Account name (default account if omitted)."
                    },
                    "attachments": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Paths under a data/ subdir (artifacts/, knowhow/, ...); MIME type comes from the extension."
                    }
                },
                "required": ["to", "subject", "body"]
            }),
        },
        ToolDefinition {
            name: tn::READ_EMAILS.to_string(),
            description: "List summaries with uid_validity and next_before_uid. Preserve the epoch with each UID.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "folder": {
                        "type": "string",
                        "description": "IMAP folder (default 'INBOX')."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Page size (default 20, max 100)."
                    },
                    "search": {
                        "type": "string",
                        "description": "IMAP search query (e.g. 'UNSEEN')."
                    },
                    "uid_validity": { "type": "integer", "description": "Required epoch for pagination." },
                    "before_uid": { "type": "integer", "description": "next_before_uid from previous page." },
                    "since": {
                        "type": "string",
                        "description": "IMAP date, e.g. '25-Feb-2026'."
                    },
                    "account": {
                        "type": "string",
                        "description": "Account name (default account if omitted)."
                    }
                },
                "required": []
            }),
        },
        ToolDefinition {
            name: tn::READ_EMAIL.to_string(),
            description: "Read an email without changing flags.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "uid_validity": { "type": "integer", "description": "Epoch from read_emails." },
                    "uid": {
                        "type": "integer",
                        "description": "Email UID from read_emails."
                    },
                    "folder": {
                        "type": "string",
                        "description": "IMAP folder (default 'INBOX')."
                    },
                    "account": {
                        "type": "string",
                        "description": "Account name (default account if omitted)."
                    }
                },
                "required": ["uid", "uid_validity"]
            }),
        },
        ToolDefinition {
            name: tn::SAVE_EMAIL_ATTACHMENT.to_string(),
            description: "Save an attachment listed by read_email. PDFs stay binary, without text extraction.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "uid_validity": { "type": "integer", "description": "Epoch from read_email." },
                    "uid": {
                        "type": "integer",
                        "description": "Email UID from read_email."
                    },
                    "attachment_index": {
                        "type": "integer",
                        "description": "Attachment index from read_email, 0-based."
                    },
                    "folder": {
                        "type": "string",
                        "description": "IMAP folder (default 'INBOX')."
                    },
                    "destination": {
                        "type": "string",
                        "description": "artifacts/ path; replaces a file there (default: a free name in artifacts/imported/email/)."
                    },
                    "account": {
                        "type": "string",
                        "description": "Account name (default account if omitted)."
                    }
                },
                "required": ["uid", "uid_validity", "attachment_index"]
            }),
        },
    ]
}
