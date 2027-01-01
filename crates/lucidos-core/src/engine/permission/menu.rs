use uuid::Uuid;

use super::{Action, GrantBreadth, Holder, Lifetime, PermissionChoice, RequestOption};

pub fn normalized_choice(words: &str) -> String {
    words
        .trim()
        .trim_end_matches(['.', '!'])
        .trim()
        .to_lowercase()
}

/// INVARIANT: Parentheses can contain a spoken qualifier, so keep them literal.
/// Strip closed square-bracket tags only when no option label contains them.
pub fn normalized_spoken_choice<'a>(
    words: &str,
    labels: impl IntoIterator<Item = &'a str>,
) -> String {
    let labels: Vec<String> = labels.into_iter().map(normalized_choice).collect();
    let mut kept = String::new();
    let mut from = 0;
    for tag in crate::engine::spoken_tags::closed_tags(words) {
        let text = &words[tag.clone()];
        if !text.starts_with('[') {
            continue;
        }
        let named = text.to_lowercase();
        if labels.iter().any(|label| label.contains(&named)) {
            continue;
        }
        kept.push_str(&words[from..tag.start]);
        kept.push(' ');
        from = tag.end;
    }
    if from == 0 {
        return normalized_choice(words);
    }
    kept.push_str(&words[from..]);
    normalized_choice(&kept.split_whitespace().collect::<Vec<_>>().join(" "))
}

pub const ALLOW_ONCE_LABEL: &str = "Allow once";
pub const ALLOW_FOR_THIS_THREAD_LABEL: &str = "Allow for this thread";
pub const ALWAYS_ALLOW_LABEL: &str = "Always allow";
pub const DONT_ALLOW_LABEL: &str = "Don't allow";
pub const ALWAYS_DENY_LABEL: &str = "Always deny";
pub const CANCEL_LABEL: &str = "Cancel";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Menu {
    pub(crate) this_thread: Option<GrantBreadth>,
    pub(crate) always: Option<GrantBreadth>,
    pub(crate) asked_ahead: bool,
}

pub fn menu(action: Action) -> Option<Menu> {
    use GrantBreadth::{Any, Asked};
    let (this_thread, always) = match action {
        Action::CreateWorkspace => (Some(Any), Some(Any)),
        Action::StopWorkspace
        | Action::StartWorkspace
        | Action::SetWorkspaceAutostart
        | Action::RenameWorkspace
        | Action::Archive
        | Action::Cancel
        | Action::Continue
        | Action::Control
        | Action::SetAside
        | Action::BringBack
        | Action::AskSideQuestion
        | Action::DismissSideQuestion => (Some(Asked), Some(Asked)),
        Action::Apply | Action::Revert | Action::EditIntelligenceLadder => (Some(Asked), None),
        Action::RunConfinementTests
        | Action::GrantTriggerPrograms
        | Action::GrantTriggerFolders
        | Action::StartRemoteThread => (None, Some(Asked)),
        Action::Discard
        | Action::SubmitDraft
        | Action::DeleteWorkspace
        | Action::RestoreWorkspace
        | Action::GrantDeviceSession
        | Action::RestoreSnapshot
        | Action::RepairOAuthHistory
        | Action::TransferHostLogs
        | Action::SendDiagnosticBundle
        | Action::ControlGateway
        | Action::ArmEventHook
        | Action::DisarmEventHook
        | Action::RemoveEventHook => (None, None),
        Action::AnswerQuestion
        | Action::ResolvePermission
        | Action::RunBatch
        | Action::RunCommand
        | Action::DenyCommand
        | Action::UseTool
        | Action::UseMcpTool
        | Action::StartTriggerCodingAgent
        | Action::ContinueOnMeteredBilling
        | Action::UseRawCredential
        | Action::Harden
        | Action::SetPlanMarker
        | Action::BuildApprovedPlan
        | Action::HandOff
        | Action::ReadWaitingReports
        | Action::CreateTopThread
        | Action::DetachChild
        | Action::SpawnSuccessor => return None,
    };
    Some(Menu {
        this_thread,
        always,
        asked_ahead: action.is_trigger_grant(),
    })
}

pub fn options(action: Action, asker: Uuid, declined: &str) -> Vec<RequestOption> {
    let Some(menu) = menu(action) else {
        return Vec::new();
    };
    let mut options = Vec::new();
    if !menu.asked_ahead {
        options.push(RequestOption {
            label: ALLOW_ONCE_LABEL.into(),
            description: "Just this one time.".into(),
            choice: PermissionChoice::grant(Lifetime::Once, Holder::Thread { thread_id: asker }),
        });
    }
    if let Some(breadth) = menu.this_thread {
        options.push(RequestOption {
            label: ALLOW_FOR_THIS_THREAD_LABEL.into(),
            description: match breadth {
                GrantBreadth::Asked => {
                    "This again, on the same target, for the rest of this thread."
                }
                GrantBreadth::Any => "This and anything like it, for the rest of this thread.",
                GrantBreadth::DeviceSession { .. } => {
                    "The described device-session scope, for this thread."
                }
            }
            .into(),
            choice: PermissionChoice::Grant {
                lifetime: Lifetime::ThisThread,
                holder: Holder::Thread { thread_id: asker },
                breadth,
            },
        });
    }
    if let Some(breadth) = menu.always {
        options.push(RequestOption {
            label: ALWAYS_ALLOW_LABEL.into(),
            description: match breadth {
                GrantBreadth::Asked => {
                    "Any thread may do this to the same target without asking, until you \
                     revoke it."
                }
                GrantBreadth::DeviceSession { .. } => {
                    "The described device-session scope, until revoked."
                }
                GrantBreadth::Any => {
                    "Any thread may do this and anything like it without asking, until you \
                     revoke it."
                }
            }
            .into(),
            choice: PermissionChoice::Grant {
                lifetime: Lifetime::Standing,
                holder: Holder::Workspace,
                breadth,
            },
        });
    }
    if menu.asked_ahead {
        options.push(RequestOption {
            label: ALWAYS_DENY_LABEL.into(),
            description: "Never ask for this again. Anything that needs it fails at once.".into(),
            choice: PermissionChoice::RefuseStanding,
        });
    }
    options.push(RequestOption {
        label: if menu.asked_ahead {
            CANCEL_LABEL
        } else {
            DONT_ALLOW_LABEL
        }
        .into(),
        description: declined.into(),
        choice: PermissionChoice::Refuse,
    });
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_square_bracket_tag_no_label_names_drops_out() {
        let labels = ["Yes", "No"];
        assert_eq!(normalized_spoken_choice("[sigh] Yes", labels), "yes");
        assert_eq!(normalized_spoken_choice("Yes [sigh]", labels), "yes");
        assert_eq!(
            normalized_spoken_choice("[sigh yes", labels),
            "[sigh yes",
            "an unclosed tag keeps its words"
        );
    }

    #[test]
    fn a_parenthesized_qualifier_stays_in_the_spoken_choice() {
        let labels = ["Yes", "No"];
        assert_eq!(
            normalized_spoken_choice("Yes (only if there is a backup)", labels),
            "yes (only if there is a backup)"
        );
        assert_eq!(
            normalized_spoken_choice("(laughs) yes.", labels),
            "(laughs) yes"
        );
    }

    #[test]
    fn labels_with_brackets_or_parentheses_match_verbatim() {
        let labels = [
            "Yes (once)",
            "Yes (always)",
            "Postgres (recommended)",
            "Yes [now]",
        ];
        assert_eq!(normalized_spoken_choice("Yes [now]", labels), "yes [now]");
        assert_eq!(normalized_spoken_choice("Yes (once)", labels), "yes (once)");
        assert_eq!(
            normalized_spoken_choice("[sigh] Yes (once).", labels),
            "yes (once)"
        );
        assert_eq!(
            normalized_spoken_choice("Postgres (Recommended)", labels),
            "postgres (recommended)"
        );
    }

    fn every_action() -> Vec<Action> {
        let all = [
            Action::Archive,
            Action::Cancel,
            Action::Control,
            Action::SubmitDraft,
            Action::AskSideQuestion,
            Action::DismissSideQuestion,
            Action::Apply,
            Action::RestoreSnapshot,
            Action::RepairOAuthHistory,
            Action::CreateWorkspace,
            Action::StopWorkspace,
            Action::StartWorkspace,
            Action::SetWorkspaceAutostart,
            Action::RenameWorkspace,
            Action::DeleteWorkspace,
            Action::RestoreWorkspace,
            Action::GrantDeviceSession,
            Action::Discard,
            Action::SetAside,
            Action::BringBack,
            Action::Revert,
            Action::AnswerQuestion,
            Action::ResolvePermission,
            Action::Continue,
            Action::Harden,
            Action::SetPlanMarker,
            Action::BuildApprovedPlan,
            Action::HandOff,
            Action::ReadWaitingReports,
            Action::RunBatch,
            Action::RunCommand,
            Action::DenyCommand,
            Action::UseTool,
            Action::UseMcpTool,
            Action::RunConfinementTests,
            Action::TransferHostLogs,
            Action::SendDiagnosticBundle,
            Action::ControlGateway,
            Action::ArmEventHook,
            Action::DisarmEventHook,
            Action::RemoveEventHook,
            Action::EditIntelligenceLadder,
            Action::GrantTriggerPrograms,
            Action::GrantTriggerFolders,
            Action::StartRemoteThread,
            Action::StartTriggerCodingAgent,
            Action::ContinueOnMeteredBilling,
            Action::UseRawCredential,
            Action::CreateTopThread,
            Action::DetachChild,
            Action::SpawnSuccessor,
        ];
        for action in all {
            match action {
                Action::Archive
                | Action::Cancel
                | Action::Control
                | Action::SubmitDraft
                | Action::AskSideQuestion
                | Action::DismissSideQuestion
                | Action::Apply
                | Action::RestoreSnapshot
                | Action::RepairOAuthHistory
                | Action::CreateWorkspace
                | Action::StopWorkspace
                | Action::StartWorkspace
                | Action::SetWorkspaceAutostart
                | Action::RenameWorkspace
                | Action::DeleteWorkspace
                | Action::RestoreWorkspace
                | Action::GrantDeviceSession
                | Action::Discard
                | Action::SetAside
                | Action::BringBack
                | Action::Revert
                | Action::AnswerQuestion
                | Action::ResolvePermission
                | Action::Continue
                | Action::Harden
                | Action::SetPlanMarker
                | Action::BuildApprovedPlan
                | Action::HandOff
                | Action::ReadWaitingReports
                | Action::RunBatch
                | Action::RunCommand
                | Action::DenyCommand
                | Action::UseTool
                | Action::UseMcpTool
                | Action::RunConfinementTests
                | Action::TransferHostLogs
                | Action::SendDiagnosticBundle
                | Action::ControlGateway
                | Action::ArmEventHook
                | Action::DisarmEventHook
                | Action::RemoveEventHook
                | Action::EditIntelligenceLadder
                | Action::GrantTriggerPrograms
                | Action::GrantTriggerFolders
                | Action::StartRemoteThread
                | Action::StartTriggerCodingAgent
                | Action::ContinueOnMeteredBilling
                | Action::UseRawCredential
                | Action::CreateTopThread
                | Action::DetachChild
                | Action::SpawnSuccessor => {}
            }
        }
        all.to_vec()
    }

    fn labels(action: Action) -> Vec<String> {
        options(action, Uuid::new_v4(), "Nothing happens.")
            .into_iter()
            .map(|o| o.label)
            .collect()
    }

    #[test]
    fn every_card_offers_exactly_its_menu() {
        let full = vec![
            ALLOW_ONCE_LABEL,
            ALLOW_FOR_THIS_THREAD_LABEL,
            ALWAYS_ALLOW_LABEL,
            DONT_ALLOW_LABEL,
        ];
        let thread_only = vec![
            ALLOW_ONCE_LABEL,
            ALLOW_FOR_THIS_THREAD_LABEL,
            DONT_ALLOW_LABEL,
        ];
        let once_only = vec![ALLOW_ONCE_LABEL, DONT_ALLOW_LABEL];
        for action in every_action() {
            let expected: Vec<&str> = match action {
                Action::CreateWorkspace
                | Action::StopWorkspace
                | Action::StartWorkspace
                | Action::SetWorkspaceAutostart
                | Action::RenameWorkspace
                | Action::Archive
                | Action::Cancel
                | Action::Continue
                | Action::Control
                | Action::SetAside
                | Action::BringBack
                | Action::AskSideQuestion
                | Action::DismissSideQuestion => full.clone(),
                Action::Apply | Action::Revert | Action::EditIntelligenceLadder => {
                    thread_only.clone()
                }
                Action::RunConfinementTests | Action::StartRemoteThread => {
                    vec![ALLOW_ONCE_LABEL, ALWAYS_ALLOW_LABEL, DONT_ALLOW_LABEL]
                }
                Action::GrantTriggerPrograms | Action::GrantTriggerFolders => {
                    vec![ALWAYS_ALLOW_LABEL, ALWAYS_DENY_LABEL, CANCEL_LABEL]
                }
                Action::Discard
                | Action::SubmitDraft
                | Action::DeleteWorkspace
                | Action::RestoreWorkspace
                | Action::GrantDeviceSession
                | Action::RestoreSnapshot
                | Action::RepairOAuthHistory
                | Action::TransferHostLogs
                | Action::SendDiagnosticBundle
                | Action::ControlGateway
                | Action::ArmEventHook
                | Action::DisarmEventHook
                | Action::RemoveEventHook => once_only.clone(),
                _ => Vec::new(),
            };
            assert_eq!(labels(action), expected, "{action:?}");
        }
    }

    #[test]
    fn lasting_options_reach_and_hold_as_the_table_says() {
        let asker = Uuid::new_v4();
        for action in every_action() {
            for option in options(action, asker, "") {
                let PermissionChoice::Grant {
                    lifetime,
                    holder,
                    breadth,
                } = option.choice
                else {
                    continue;
                };
                let any = action == Action::CreateWorkspace && lifetime != Lifetime::Once;
                assert_eq!(breadth == GrantBreadth::Any, any, "{action:?} {lifetime:?}");
                let expected = if lifetime == Lifetime::Standing {
                    Holder::Workspace
                } else {
                    Holder::Thread { thread_id: asker }
                };
                assert_eq!(holder, expected, "{action:?} {lifetime:?}");
            }
        }
    }

    #[test]
    fn host_log_transfer_requires_once_only_thread_bound_exact_consent() {
        let action: Action = serde_json::from_str("\"transfer-host-logs\"").unwrap();
        let asker = Uuid::new_v4();
        let offered = options(action, asker, "The host logs were not sent.");
        assert_eq!(labels(action), vec![ALLOW_ONCE_LABEL, DONT_ALLOW_LABEL]);
        assert_eq!(
            offered[0].choice,
            PermissionChoice::Grant {
                lifetime: Lifetime::Once,
                holder: Holder::Thread { thread_id: asker },
                breadth: GrantBreadth::Asked,
            }
        );
        assert!(!action.proposable());
        assert!(!action.is_workspace_verb());
        assert!(!action.is_engine_step());
    }

    #[test]
    fn gateway_control_and_diagnostic_send_need_an_explicit_once_only_tap() {
        for action in [Action::ControlGateway, Action::SendDiagnosticBundle] {
            assert_eq!(labels(action), vec![ALLOW_ONCE_LABEL, DONT_ALLOW_LABEL]);
            assert!(!action.proposable());
            assert!(action.needs_own_tap());
        }
    }
}
