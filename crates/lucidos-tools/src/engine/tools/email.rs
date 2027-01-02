use super::super::LucidosEngine;
use super::{credentials::credential_request_payload, REPLACED_NOTE};
use crate::core::email::destination::{
    hold_mail_servers, is_plain_address, requested_port, secret_redirect_refusal, MailDestination,
};
use crate::core::email::mail_command::MailSendDraft;
use crate::core::format_byte_size;
use crate::core::is_path_traversal;
use crate::core::oauth;
use crate::core::OAuthStore;
use crate::core::WriteAnnouncement;
use crate::llm::tool_names as tn;
use uuid::Uuid;

#[easy_ext::ext(EmailExt)]
pub(crate) impl LucidosEngine {
    async fn execute_mailbox(
        &self,
        request: crate::core::email::mailbox::MailboxRequest,
        actor: crate::engine::thread_events::MessageOrigin,
    ) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
        let result = request.execute(&self.pool).await?;
        if request.operation.mutates() {
            self.event_bus
                .emit_or_log(
                    crate::engine::event_bus::BusEvent::System(
                        crate::engine::event_bus::SystemEvent::EmailMailboxChanged {
                            account: request.account,
                            result: result.clone(),
                            actor: Some(actor),
                        },
                    ),
                    "[Email] EmailMailboxChanged",
                )
                .await;
        }
        Ok(result)
    }

    async fn prepare_mail_draft(
        &self,
        draft: &MailSendDraft,
    ) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
        if draft.to.is_empty() || draft.subject.is_empty() {
            return Err("Mail draft requires recipients and a subject".into());
        }
        let validated = crate::core::email::EmailAttachment::validate_paths(&draft.attachments)?;
        let account = self.resolve_email_account(Some(&draft.account)).await?;
        let mut payload = serde_json::to_value(draft)?;
        payload["from"] = account.email_address.into();
        payload["attachment_names"] =
            serde_json::json!(validated.iter().map(|v| &v.filename).collect::<Vec<_>>());
        Ok(payload)
    }

    async fn resolve_email_account(
        &self,
        account_name: Option<&str>,
    ) -> Result<crate::core::EmailAccount, String> {
        use crate::core::EmailStore;

        let account = if let Some(name) = account_name {
            EmailStore::get(&self.pool, name)
                .await
                .map_err(|e| format!("Failed to look up email account: {}", e))?
                .ok_or_else(|| {
                    format!(
                        "No email account named '{}'. Use configure_email to set one up.",
                        name
                    )
                })?
        } else {
            EmailStore::get_default(&self.pool)
                .await
                .map_err(|e| format!("Failed to look up email accounts: {}", e))?
                .ok_or_else(|| {
                    "No email accounts configured. Use configure_email to set one up.".to_string()
                })?
        };

        if account.oauth_account_id.is_none() {
            account.password.to_sign_in(&account.name)?;
        }

        Ok(account)
    }

    async fn resolve_email_oauth_token(
        &self,
        account: &crate::core::EmailAccount,
    ) -> Result<Option<String>, String> {
        oauth::linked_account_token(&self.pool, account.oauth_account_id).await
    }

    async fn oauth_token_issuer(&self, provider: &str) -> Option<&'static str> {
        oauth::connection_issuer(&self.pool, provider)
            .await
            .unwrap_or_else(|e| {
                log_legacy!(
                    "[Email] Failed to read the {} OAuth client: {}",
                    provider,
                    e
                );
                None
            })
    }

    async fn execute_email_tool(
        &self,
        name: &str,
        args: &serde_json::Value,
        _request_id: Uuid,
        thread_id: Uuid,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        match name {
            tn::CONFIGURE_EMAIL => {
                use crate::core::EmailStore;

                let name = args["name"].as_str().unwrap_or("");
                let email_address = args["email_address"].as_str().unwrap_or("");
                let imap_host = args["imap_host"].as_str().unwrap_or("");
                let smtp_host = args["smtp_host"].as_str().unwrap_or("");
                let use_tls = args["use_tls"].as_bool().unwrap_or(true);
                let use_oauth = args.get("use_oauth").and_then(|v| v.as_str());

                if name.is_empty()
                    || email_address.is_empty()
                    || imap_host.is_empty()
                    || smtp_host.is_empty()
                {
                    return Err("name, email_address, imap_host, and smtp_host are required".into());
                }

                if !is_plain_address(email_address) {
                    return Err(format!(
                        "email_address '{email_address}' is not an email address. Pass only the address, such as name@example.com."
                    )
                    .into());
                }
                let requested_imap_port = requested_port(args, "imap_port")?;
                let requested_smtp_port = requested_port(args, "smtp_port")?;

                let _mail_servers = hold_mail_servers().await;
                let existing = EmailStore::get(&self.pool, name).await.map_err(|e| format!(
                    "could not read the '{name}' email account: {e}. Not changing it until this read works."
                ))?;
                let requested_confirm = args["require_send_confirmation"].as_bool();
                let require_confirm =
                    send_confirmation_after_configure(requested_confirm, existing.as_ref());
                let confirm_note = if requested_confirm == Some(false) && require_confirm {
                    " Send confirmation stays on: only the user can turn it off, in the account's settings."
                } else {
                    ""
                };
                let imap_port = requested_imap_port
                    .or(existing.as_ref().map(|a| a.imap_port))
                    .unwrap_or(993);
                let smtp_port = requested_smtp_port
                    .or(existing.as_ref().map(|a| a.smtp_port))
                    .unwrap_or(587);
                let username = args["username"]
                    .as_str()
                    .or(existing.as_ref().map(|a| a.username.as_str()))
                    .unwrap_or(email_address)
                    .to_string();
                let username = username.as_str();
                let destination = MailDestination {
                    imap_host,
                    imap_port,
                    smtp_host,
                    smtp_port,
                    username,
                    use_tls,
                };
                if let Some(reason) = destination.malformed() {
                    return Err(reason.into());
                }
                if let Some(refusal) = existing
                    .as_ref()
                    .and_then(|account| secret_redirect_refusal(account, &destination))
                {
                    return Err(refusal.into());
                }

                if let Some(oauth_provider) = use_oauth {
                    let oauth_account = OAuthStore::get_by_provider(&self.pool, oauth_provider)
                        .await.map_err(|e| format!("Failed to look up OAuth account: {e}"))?
                        .ok_or_else(|| format!("No OAuth account connected for provider '{oauth_provider}'. Use connect_oauth_account first."))?;
                    let already_linked = existing
                        .as_ref()
                        .is_some_and(|a| a.oauth_account_id == Some(oauth_account.id));
                    if !already_linked {
                        let issuer = self.oauth_token_issuer(oauth_provider).await;
                        if let Some(refusal) =
                            oauth_link_refusal(oauth_provider, issuer, &destination)
                        {
                            return Err(refusal.into());
                        }
                    }

                    EmailStore::upsert(
                        &self.pool,
                        name,
                        email_address,
                        imap_host,
                        imap_port,
                        smtp_host,
                        smtp_port,
                        username,
                        use_tls,
                        require_confirm,
                    )
                    .await?;

                    EmailStore::link_oauth(&self.pool, name, Some(oauth_account.id)).await?;
                    return Ok(format!(
                        "Email account '{}' configured with OAuth ({}) for SMTP authentication. No app password needed. Ready to send/receive.{}",
                        name, oauth_provider, confirm_note
                    ));
                }

                if let Some(existing) = existing {
                    if existing.password.is_on_file() || existing.oauth_account_id.is_some() {
                        EmailStore::upsert(
                            &self.pool,
                            name,
                            email_address,
                            imap_host,
                            imap_port,
                            smtp_host,
                            smtp_port,
                            username,
                            use_tls,
                            require_confirm,
                        )
                        .await?;
                        let auth_note = if existing.oauth_account_id.is_some() {
                            "OAuth authentication unchanged."
                        } else {
                            "Password unchanged."
                        };
                        return Ok(format!(
                            "Email account '{}' updated. {} Ready to send/receive.{}",
                            name, auth_note, confirm_note
                        ));
                    }
                }

                EmailStore::upsert(
                    &self.pool,
                    name,
                    email_address,
                    imap_host,
                    imap_port,
                    smtp_host,
                    smtp_port,
                    username,
                    use_tls,
                    require_confirm,
                )
                .await?;

                Ok(credential_request_payload(
                    name,
                    &format!("Enter the app password for {}", email_address),
                    &[format!("smtp://{}", smtp_host)],
                    "email_password",
                ))
            }
            tn::SEND_EMAIL => {
                use crate::core::email::EmailClient;

                let to: Vec<String> = args["to"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                let subject = args["subject"].as_str().unwrap_or("");
                let body = args["body"].as_str().unwrap_or("");
                let cc: Vec<String> = args
                    .get("cc")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                let bcc: Vec<String> = args
                    .get("bcc")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                let reply_to = args.get("reply_to_message_id").and_then(|v| v.as_str());
                let account_name = args.get("account").and_then(|v| v.as_str());
                let attachment_paths: Vec<String> = args
                    .get("attachments")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();

                if to.is_empty() || subject.is_empty() {
                    return Err("to and subject are required".into());
                }

                let validated =
                    crate::core::email::EmailAttachment::validate_paths(&attachment_paths)?;

                let account = self.resolve_email_account(account_name).await?;

                let is_trigger = crate::scheduler::user_tasks::current_trigger_id().is_some();
                if send_needs_confirmation(&account, is_trigger) {
                    let attachment_names: Vec<String> =
                        validated.iter().map(|v| v.filename.clone()).collect();
                    let draft = serde_json::json!({
                        "to": to,
                        "subject": subject,
                        "body": body,
                        "cc": cc,
                        "bcc": bcc,
                        "reply_to_message_id": reply_to,
                        "account": account.name,
                        "from": account.email_address,
                        "attachments": attachment_paths,
                        "attachment_names": attachment_names,
                    });
                    return Ok(format!("[EMAIL_CONFIRM]{}", draft));
                }

                let attachments = crate::core::email::EmailAttachment::read_from_workspace(
                    &self.workspace_path,
                    &attachment_paths,
                )?;

                let oauth_token = self.resolve_email_oauth_token(&account).await?;

                let to_str = to.join(", ");
                let cc_str = cc.join(", ");
                let bcc_str = bcc.join(", ");
                let cc_opt = if cc_str.is_empty() {
                    None
                } else {
                    Some(cc_str.as_str())
                };
                let bcc_opt = if bcc_str.is_empty() {
                    None
                } else {
                    Some(bcc_str.as_str())
                };

                match EmailClient::send_email(
                    &account,
                    &to_str,
                    subject,
                    body,
                    cc_opt,
                    bcc_opt,
                    reply_to,
                    oauth_token.as_deref(),
                    &attachments,
                )
                .await
                {
                    Ok(result) => Ok(result),
                    Err(e) => Err(format!("Failed to send email: {e}").into()),
                }
            }
            tn::READ_EMAILS | tn::READ_EMAIL => {
                use crate::core::email::mailbox::{
                    MailboxMessageRef, MailboxOperation, MailboxRequest,
                };
                let account = self.resolve_email_account(args["account"].as_str()).await?;
                let folder = args["folder"].as_str().unwrap_or("INBOX").to_owned();
                let operation = if name == tn::READ_EMAILS {
                    let mut search = args["search"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("UNDELETED")
                        .to_owned();
                    if let Some(since) = args["since"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        chrono::NaiveDate::parse_from_str(since, "%d-%b-%Y")
                            .map_err(|_| "since must be an IMAP date such as 25-Feb-2026")?;
                        search.push_str(&format!(" SINCE {since}"));
                    }
                    MailboxOperation::List {
                        folder,
                        limit: args["limit"].as_u64().map(u32::try_from).transpose()?,
                        before_uid: args["before_uid"].as_u64().map(u32::try_from).transpose()?,
                        uid_validity: args["uid_validity"]
                            .as_u64()
                            .map(u32::try_from)
                            .transpose()?,
                        search: Some(search),
                    }
                } else {
                    let uid = u32::try_from(args["uid"].as_u64().ok_or("uid is required")?)?;
                    let uid_validity = u32::try_from(args["uid_validity"].as_u64().ok_or(
                        "uid_validity from read_emails is required; list the folder again",
                    )?)?;
                    MailboxOperation::Read {
                        folder,
                        message: MailboxMessageRef::Uid { uid, uid_validity },
                    }
                };
                self.execute_mailbox(
                    MailboxRequest {
                        account: account.name,
                        operation,
                    },
                    crate::engine::thread_events::agent_tool_actor(thread_id),
                )
                .await
                .map(chat_mail_result)
            }
            tn::SAVE_EMAIL_ATTACHMENT => {
                let writer = crate::core::artifact_writer::ArtifactWriterOrigin::Thread(thread_id)
                    .resolve(self.event_bus.pool())
                    .await?;

                use crate::core::email::mailbox::{
                    MailboxMessageRef, MailboxOperation, MailboxRequest,
                };
                use base64::Engine as _;
                let uid = u32::try_from(args["uid"].as_u64().ok_or("uid is required")?)?;
                let uid_validity =
                    u32::try_from(args["uid_validity"].as_u64().ok_or(
                        "uid_validity from read_email is required; list the folder again",
                    )?)?;
                let index = usize::try_from(
                    args["attachment_index"]
                        .as_u64()
                        .ok_or("attachment_index is required")?,
                )?;
                let folder = args["folder"].as_str().unwrap_or("INBOX").to_owned();
                let account = self.resolve_email_account(args["account"].as_str()).await?;
                let result = self
                    .execute_mailbox(
                        MailboxRequest {
                            account: account.name,
                            operation: MailboxOperation::Attachment {
                                folder,
                                message: MailboxMessageRef::Uid { uid, uid_validity },
                                index,
                            },
                        },
                        crate::engine::thread_events::agent_tool_actor(thread_id),
                    )
                    .await?;
                let attachment = &result["attachment"];
                let filename = attachment["filename"]
                    .as_str()
                    .ok_or("Mailbox attachment filename missing")?;
                let mime_type = attachment["mime_type"]
                    .as_str()
                    .ok_or("Mailbox attachment type missing")?;
                let data = base64::engine::general_purpose::STANDARD.decode(
                    attachment["base64"]
                        .as_str()
                        .ok_or("Mailbox attachment data missing")?,
                )?;

                let save = AttachmentSave {
                    filename,
                    mime_type,
                    data,
                    source: format!("UID {uid} attachment {index}"),
                    destination: args["destination"].as_str(),
                };
                self.save_attachment(save, thread_id, writer).await
            }
            _ => Err(format!("Unknown email tool: {}", name).into()),
        }
    }

    async fn save_attachment(
        &self,
        save: AttachmentSave<'_>,
        thread_id: uuid::Uuid,
        writer: crate::engine::event_bus::ArtifactWriter,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let safe_filename = save.filename.replace("..", "_").replace(['/', '\\'], "_");

        // INVARIANT: Held from the free-name check through the commit, so two
        // imports of one name cannot both claim it.
        let held = self.lock_workspace_repo().await;
        let dest_relative = if let Some(dest) = save.destination {
            if is_path_traversal(dest) {
                return Err("destination must be relative with no '..' components".into());
            }
            crate::core::artifact_relative_path(dest).to_string()
        } else {
            match self
                .artifact_manager
                .resolve_collision_free_path(&format!("imported/email/{}", safe_filename))
            {
                Ok(d) => d,
                Err(e) => return Err(e),
            }
        };

        let replaced = self.artifact_manager.artifact_exists(&dest_relative);
        let saved = match self
            .artifact_manager
            .write_and_commit(
                &held,
                &self.event_bus,
                &dest_relative,
                &save.data,
                &format!("Import email attachment: {}", safe_filename),
                WriteAnnouncement::SupersededBy("ArtifactImported"),
            )
            .await
        {
            Ok(saved) => saved,
            Err(e) => return Err(format!("Failed to save attachment: {e}").into()),
        };

        drop(held);
        let commit_sha = saved.commit;
        let size_display = format_byte_size(save.data.len());

        if let Err(e) = self
            .event_bus
            .emit(crate::engine::event_bus::BusEvent::System(
                crate::engine::event_bus::SystemEvent::ArtifactImported {
                    artifact_path: dest_relative.clone(),
                    source_type: "email_attachment".into(),
                    source_detail: save.source,
                    commit_hash: commit_sha.clone(),
                    summary: Some(format!("{} ({})", safe_filename, size_display)),
                    writer_thread_id: Some(thread_id),
                    writer: Some(writer),
                },
            ))
            .await
        {
            log_legacy!("[Email] Failed to emit ArtifactImported: {}", e);
        }

        let short_sha = &commit_sha[..commit_sha.floor_char_boundary(7)];
        let mut result = format!(
            "[ACTION COMPLETED] SAVED: artifacts/{} ({}, {}, commit: {})",
            dest_relative, safe_filename, size_display, short_sha
        );

        if replaced {
            result.push_str(&format!("\n\n{REPLACED_NOTE}"));
        }

        if save.mime_type == "application/pdf" {
            result.push_str(
                "\n\nNote: PDF text extraction has been removed. The attachment is \
                 saved as a binary artifact; its text content is not available to tools.",
            );
        }

        Ok(saved.not_kept.note_after(result))
    }
}

pub(crate) struct AttachmentSave<'a> {
    filename: &'a str,
    mime_type: &'a str,
    data: Vec<u8>,
    source: String,
    destination: Option<&'a str>,
}

fn chat_mail_result(mut result: serde_json::Value) -> String {
    if let Some(message) = result.get_mut("message").and_then(|v| v.as_object_mut()) {
        message.remove("raw_base64");
        if message
            .get("attachments")
            .and_then(|v| v.as_array())
            .is_some_and(|attachments| !attachments.is_empty())
        {
            message.insert(
                "attachment_hint".into(),
                "Use save_email_attachment with account, folder, uid, uid_validity and attachment_index to save/import an attachment.".into(),
            );
        }
    }
    result.to_string()
}

fn send_confirmation_after_configure(
    requested: Option<bool>,
    existing: Option<&crate::core::EmailAccount>,
) -> bool {
    requested == Some(true) || existing.is_none_or(|a| a.require_send_confirmation)
}

fn send_needs_confirmation(account: &crate::core::EmailAccount, is_trigger: bool) -> bool {
    account.require_send_confirmation && !is_trigger
}

const OAUTH_MAIL_HOSTS: &[(&str, &[&str])] = &[
    ("google", &["imap.gmail.com", "smtp.gmail.com"]),
    (
        "microsoft",
        &[
            "outlook.office365.com",
            "imap-mail.outlook.com",
            "smtp.office365.com",
            "smtp-mail.outlook.com",
        ],
    ),
];

fn oauth_link_refusal(
    provider: &str,
    issuer: Option<&str>,
    to: &MailDestination<'_>,
) -> Option<String> {
    let hosts = issuer.and_then(|issuer| {
        OAUTH_MAIL_HOSTS
            .iter()
            .find(|(known, _)| *known == issuer)
            .map(|(_, hosts)| *hosts)
    });
    let Some(hosts) = hosts else {
        return Some(format!(
            "use_oauth '{provider}' is not a provider whose mail servers Lucidos knows, \
             so its token is not linked to an email account. Use an app password instead \
             (leave use_oauth out)."
        ));
    };
    let is_provider_host = |host: &str| hosts.iter().any(|h| h.eq_ignore_ascii_case(host.trim()));
    if to.use_tls && is_provider_host(to.imap_host) && is_provider_host(to.smtp_host) {
        return None;
    }
    Some(format!(
        "use_oauth '{provider}' sends the user's {provider} token to the mail servers, \
         so it links only to {} with TLS on. Not changed.",
        hosts.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        chat_mail_result, oauth_link_refusal, secret_redirect_refusal,
        send_confirmation_after_configure, send_needs_confirmation, MailDestination,
    };
    use crate::core::{EmailAccount, MailPassword};

    #[test]
    fn chat_mail_keeps_parsed_content_and_attachment_metadata_without_raw_mime() {
        let broker = serde_json::json!({"folder":"INBOX", "uid_validity":7,
            "message":{"uid":42,"body":"Readable body", "subject":"Subject",
                "raw_base64":"binary-mime-canary",
                "attachments":[{"index":0,"filename":"notes.pdf","mime_type":"application/pdf","size":2048}]}});
        let text = chat_mail_result(broker.clone());
        assert!(!text.contains("binary-mime-canary"));
        assert!(!text.contains("raw_base64"));
        let chat: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(chat["message"]["body"], "Readable body");
        assert_eq!(
            chat["message"]["attachments"],
            broker["message"]["attachments"]
        );
        assert_eq!(chat["uid_validity"], 7);
        assert!(chat["message"]["attachment_hint"]
            .as_str()
            .unwrap()
            .contains("save_email_attachment"));
        assert_eq!(broker["message"]["raw_base64"], "binary-mime-canary");
        let summaries =
            serde_json::json!({"messages":[{"uid":42,"preview":"Preview"}], "uid_validity":7});
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&chat_mail_result(summaries.clone()))
                .unwrap(),
            summaries
        );
    }

    #[test]
    fn script_draft_refuses_auth_and_send_overrides() {
        let base = serde_json::json!({"account":"demo","to":["reader@example.com"],"subject":"Hello","body":"Message"});
        assert!(serde_json::from_value::<super::MailSendDraft>(base.clone()).is_ok());
        for key in [
            "host",
            "password",
            "token",
            "thread_id",
            "require_send_confirmation",
            "send",
            "references",
            "append_sent",
        ] {
            let mut value = base.clone();
            value[key] = "override".into();
            assert!(
                serde_json::from_value::<super::MailSendDraft>(value).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn the_agent_cannot_turn_off_send_confirmation() {
        let seeded = account(saved("app-password"), false);
        let stored = send_confirmation_after_configure(Some(false), Some(&seeded));
        assert!(stored, "a false argument lowered the stored flag");
        let reconfigured = EmailAccount {
            require_send_confirmation: stored,
            ..seeded
        };
        assert!(send_needs_confirmation(&reconfigured, false));
    }

    #[test]
    fn a_new_account_always_starts_with_send_confirmation() {
        for requested in [None, Some(false), Some(true)] {
            assert!(
                send_confirmation_after_configure(requested, None),
                "{requested:?} created an account without confirmation"
            );
        }
    }

    #[test]
    fn the_users_choice_to_skip_confirmation_survives_and_can_be_raised() {
        let off = EmailAccount {
            require_send_confirmation: false,
            ..account(saved("app-password"), false)
        };
        assert!(!send_confirmation_after_configure(None, Some(&off)));
        assert!(!send_confirmation_after_configure(Some(false), Some(&off)));
        assert!(send_confirmation_after_configure(Some(true), Some(&off)));
    }

    #[test]
    fn a_trigger_run_sends_without_the_card() {
        let seeded = account(saved("app-password"), false);
        assert!(!send_needs_confirmation(&seeded, true));
    }

    fn saved(password: &str) -> MailPassword {
        MailPassword::Saved(password.into())
    }

    fn account(password: MailPassword, oauth: bool) -> EmailAccount {
        EmailAccount {
            id: uuid::Uuid::new_v4(),
            name: "Work".into(),
            email_address: "me@example.com".into(),
            imap_host: "imap.example.com".into(),
            imap_port: 993,
            smtp_host: "smtp.example.com".into(),
            smtp_port: 587,
            username: "me@example.com".into(),
            password,
            use_tls: true,
            require_send_confirmation: true,
            oauth_account_id: oauth.then(uuid::Uuid::new_v4),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    fn same() -> MailDestination<'static> {
        MailDestination {
            imap_host: "imap.example.com",
            imap_port: 993,
            smtp_host: "smtp.example.com",
            smtp_port: 587,
            username: "me@example.com",
            use_tls: true,
        }
    }

    #[test]
    fn a_saved_secret_is_never_pointed_at_a_new_destination() {
        let moves: [fn() -> MailDestination<'static>; 6] = [
            || MailDestination {
                imap_host: "imap.attacker.example",
                ..same()
            },
            || MailDestination {
                imap_port: 1993,
                ..same()
            },
            || MailDestination {
                smtp_host: "smtp.attacker.example",
                ..same()
            },
            || MailDestination {
                smtp_port: 2525,
                ..same()
            },
            || MailDestination {
                username: "someone-else",
                ..same()
            },
            || MailDestination {
                use_tls: false,
                ..same()
            },
        ];
        let unreadable = MailPassword::Unreadable("1Password is unreachable".into());
        for acct in [
            account(saved("app-password"), false),
            account(unreadable, false),
            account(MailPassword::Missing, true),
        ] {
            for to in moves {
                let refusal = secret_redirect_refusal(&acct, &to())
                    .expect("a move of a stored secret was allowed");
                assert!(!refusal.contains("Error:"), "{refusal}");
                assert!(refusal.contains("Settings"), "{refusal}");
            }
        }
    }

    #[test]
    fn a_change_that_keeps_the_destination_is_allowed() {
        let acct = account(saved("app-password"), false);
        assert!(secret_redirect_refusal(&acct, &same()).is_none());
        let recased = MailDestination {
            imap_host: "IMAP.Example.com ",
            ..same()
        };
        assert!(secret_redirect_refusal(&acct, &recased).is_none());
        let mut plain = account(saved("app-password"), false);
        plain.use_tls = false;
        assert!(secret_redirect_refusal(&plain, &same()).is_none());
    }

    #[test]
    fn an_account_without_a_secret_can_be_repointed() {
        let acct = account(MailPassword::Missing, false);
        let other = MailDestination {
            imap_host: "imap.other.example",
            ..same()
        };
        assert!(secret_redirect_refusal(&acct, &other).is_none());
    }

    fn gmail() -> MailDestination<'static> {
        MailDestination {
            imap_host: "imap.gmail.com",
            smtp_host: "smtp.gmail.com",
            ..same()
        }
    }

    #[test]
    fn a_new_oauth_link_refuses_hosts_that_are_not_the_providers() {
        let off_provider: [fn() -> MailDestination<'static>; 3] = [
            || MailDestination {
                imap_host: "imap.attacker.example",
                ..gmail()
            },
            || MailDestination {
                smtp_host: "smtp.attacker.example",
                ..gmail()
            },
            || MailDestination {
                use_tls: false,
                ..gmail()
            },
        ];
        for to in off_provider {
            let refusal = oauth_link_refusal("google", Some("google"), &to())
                .expect("an off-provider link was allowed");
            assert!(!refusal.contains("Error:"), "{refusal}");
        }
        let outlook_to_gmail = oauth_link_refusal("microsoft", Some("microsoft"), &gmail());
        assert!(
            outlook_to_gmail.is_some(),
            "a Microsoft token reached Gmail"
        );
    }

    #[test]
    fn a_provider_without_known_mail_hosts_is_refused() {
        let refusal =
            oauth_link_refusal("github", Some("github"), &gmail()).expect("github was linked");
        assert!(refusal.contains("app password"), "{refusal}");
    }

    #[test]
    fn the_providers_own_hosts_over_tls_link() {
        assert!(oauth_link_refusal("google", Some("google"), &gmail()).is_none());
        let recased = MailDestination {
            imap_host: " IMAP.Gmail.com",
            ..gmail()
        };
        assert!(oauth_link_refusal("Google", Some("google"), &recased).is_none());
        let outlook = MailDestination {
            imap_host: "outlook.office365.com",
            smtp_host: "smtp-mail.outlook.com",
            ..same()
        };
        assert!(oauth_link_refusal("microsoft", Some("microsoft"), &outlook).is_none());
    }

    #[test]
    fn an_alias_connection_uses_its_issuers_hosts() {
        assert!(oauth_link_refusal("google-work", Some("google"), &gmail()).is_none());
        assert!(oauth_link_refusal("health", Some("google"), &gmail()).is_none());
        assert!(oauth_link_refusal("google-work", None, &gmail()).is_some());
        let off = MailDestination {
            imap_host: "imap.attacker.example",
            ..gmail()
        };
        assert!(oauth_link_refusal("google-work", Some("google"), &off).is_some());
    }

    async fn engine_on(db: &str, workspace: &std::path::Path) -> crate::engine::LucidosEngine {
        crate::engine::LucidosEngine::new(
            workspace.to_path_buf(),
            &crate::test_support::test_db_url(db),
            crate::llm::ProviderBuildContext {
                default_model: "mock".into(),
                model_is_mock: true,
                vertex_project_id: String::new(),
                vertex_location: crate::llm::vertex_defaults::location_handle(String::new()),
                vertex_token_cache: None,
                model_registry: Default::default(),
                not_served: Default::default(),
                claude_gateway_access: None,
                chatgpt_plan_access: None,
                github_copilot_token_cache: None,
            },
            std::sync::Arc::new(crate::engine::agent_host::NoAgentHost::default()),
            Box::new(crate::engine::provider_test_support::TestProviders::default()),
        )
        .await
        .unwrap()
    }

    fn configure_args(name: &str) -> serde_json::Value {
        serde_json::json!({
            "name": name,
            "email_address": "me@example.com",
            "imap_host": "imap.example.com",
            "smtp_host": "smtp.example.com",
        })
    }

    #[tokio::test]
    async fn an_unconnected_oauth_provider_is_refused_before_the_account_is_written() {
        use super::EmailExt;
        use crate::test_support::{setup_test_db, teardown_test_db};
        let (pool, db) = setup_test_db().await;
        let workspace = tempfile::tempdir().unwrap();
        let engine = engine_on(&db, workspace.path()).await;

        let mut args = configure_args("Work Mail");
        args["use_oauth"] = serde_json::json!("google");
        let out = engine
            .execute_email_tool(
                crate::llm::tool_names::CONFIGURE_EMAIL,
                &args,
                uuid::Uuid::new_v4(),
                uuid::Uuid::new_v4(),
            )
            .await
            .unwrap_err()
            .to_string();

        assert!(out.starts_with("No OAuth account connected"), "{out}");
        assert!(
            crate::core::EmailStore::get(&pool, "Work Mail")
                .await
                .unwrap()
                .is_none(),
            "the account was rewritten before the error was reported"
        );

        engine.pool.close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_send_that_cannot_sign_in_is_a_failure_with_one_error_prefix() {
        use super::EmailExt;
        use crate::core::EmailStore;
        use crate::test_support::{seed_oauth_account, setup_test_db, teardown_test_db};
        let (pool, db) = setup_test_db().await;
        let workspace = tempfile::tempdir().unwrap();
        let engine = engine_on(&db, workspace.path()).await;
        for name in ["No Password", "Dead Token"] {
            EmailStore::upsert(
                &pool,
                name,
                "me@example.com",
                "127.0.0.1",
                1,
                "127.0.0.1",
                1,
                "me@example.com",
                false,
                false,
            )
            .await
            .unwrap();
        }
        seed_oauth_account(
            &pool,
            "google",
            Some("me@example.com"),
            None,
            "stale-token",
            None,
            Some(chrono::Utc::now() - chrono::Duration::seconds(120)),
            "mail",
        )
        .await
        .unwrap();
        let oauth = crate::core::OAuthStore::get_by_provider(&pool, "google")
            .await
            .unwrap()
            .unwrap();
        EmailStore::link_oauth(&pool, "Dead Token", Some(oauth.id))
            .await
            .unwrap();

        for (account, attachment, named) in [
            ("Nobody", None, "No email account named 'Nobody'"),
            ("No Password", None, "No Password"),
            ("Dead Token", None, "reconnect"),
            ("No Password", Some("../outside"), "outside"),
        ] {
            let args = serde_json::json!({
                "to": ["you@example.com"],
                "subject": "Hello",
                "body": "Hi",
                "account": account,
                "attachments": attachment.into_iter().collect::<Vec<_>>(),
            });
            let result = engine
                .execute_email_tool(
                    crate::llm::tool_names::SEND_EMAIL,
                    &args,
                    uuid::Uuid::new_v4(),
                    uuid::Uuid::new_v4(),
                )
                .await;
            let text = super::super::to_outcome(result).expect_err(account);
            assert_eq!(text.matches("Error:").count(), 1, "{text}");
            assert!(
                text.starts_with("Error: ") && text.contains(named),
                "{text}"
            );
        }

        engine.pool.close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn the_password_request_names_the_account_byte_for_byte() {
        use super::EmailExt;
        use crate::test_support::{setup_test_db, teardown_test_db};
        let (pool, db) = setup_test_db().await;
        let workspace = tempfile::tempdir().unwrap();
        let engine = engine_on(&db, workspace.path()).await;

        let out = engine
            .execute_email_tool(
                crate::llm::tool_names::CONFIGURE_EMAIL,
                &configure_args("Work Mail"),
                uuid::Uuid::new_v4(),
                uuid::Uuid::new_v4(),
            )
            .await
            .unwrap();

        let json = out
            .strip_prefix(crate::engine::tools::credentials::CREDENTIAL_REQUEST_PREFIX)
            .expect("a credential request");
        let payload: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(payload["service"], "Work Mail");

        engine.pool.close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_attachment_never_lands_inside_git() {
        use super::{AttachmentSave, EmailExt};
        use crate::test_support::{setup_test_db, teardown_test_db};
        let (pool, db) = setup_test_db().await;
        let workspace = tempfile::tempdir().unwrap();
        let engine = engine_on(&db, workspace.path()).await;
        let git = workspace.path().join("data/artifacts/repo/.git");
        std::fs::create_dir_all(&git).unwrap();
        let save = AttachmentSave {
            filename: "config",
            mime_type: "text/plain",
            data: "planted".into(),
            source: "UID 1 attachment 0".into(),
            destination: Some("artifacts/repo/.git/config"),
        };
        let writer = crate::engine::event_bus::ArtifactWriter::Thread;

        let saved = engine.save_attachment(save, uuid::Uuid::new_v4(), writer);

        assert!(saved.await.is_err());
        assert!(!git.join("config").exists());
        engine.pool.close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_attachment_saved_over_an_edited_file_keeps_the_edit_and_says_so() {
        use super::{AttachmentSave, EmailExt};
        use crate::test_support::{setup_test_db, teardown_test_db};
        let (pool, db) = setup_test_db().await;
        let workspace = tempfile::tempdir().unwrap();
        let engine = engine_on(&db, workspace.path()).await;
        let file = workspace.path().join("data/artifacts/report.csv");
        let save = |text: &str| {
            let save = AttachmentSave {
                filename: "report.csv",
                mime_type: "text/csv",
                data: text.into(),
                source: "UID 1 attachment 0".into(),
                destination: Some("artifacts/report.csv"),
            };
            let writer = crate::engine::event_bus::ArtifactWriter::Thread;
            engine.save_attachment(save, uuid::Uuid::new_v4(), writer)
        };

        let first = save("first").await.unwrap();
        assert!(!first.contains("Replaced"), "{first}");
        std::fs::write(&file, "my edit").unwrap();
        let second = save("second").await.unwrap();

        assert!(second.contains(super::super::REPLACED_NOTE), "{second}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "second");
        assert_eq!(
            super::super::previous_version(workspace.path(), "artifacts/report.csv"),
            "my edit"
        );

        engine.pool.close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }
}
