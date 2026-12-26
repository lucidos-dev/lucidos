use crate::engine::change_ops::{PlanHold, ProposalHold};
use crate::engine::context_ceiling::CeilingCrossing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEndRequirement {
    ReadDecision,
    /// INVARIANT: The session grew past its context ceiling: a session re-entry, since
    /// only the agent can write the handoff narrative. It outranks the hold,
    /// whose work the successor session then owes.
    CeilingHandoff(CeilingCrossing),
    StartApprovedPlan,
    Reentry(ProposalHold),
    ProposalHook,
    AutoCommitHookFailure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CeilingFacts {
    pub owed: Option<CeilingCrossing>,
    pub busy: bool,
}

impl CeilingFacts {
    pub fn crossing(&self) -> Option<CeilingCrossing> {
        self.owed.filter(|_| !self.busy)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionFacts {
    pub head: Option<String>,
    /// INVARIANT: Why the proposal hold kept this idle's work, if it did. Never set
    /// while a handoff is pending: the successor session owes it then.
    pub held: Option<ProposalHold>,
    pub approved_plan_unstarted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnEndState {
    pub read_decided: bool,
    pub session: Option<SessionFacts>,
    pub ceiling: Option<CeilingCrossing>,
    proposal_hook: Option<ProposalHookReentry>,
    auto_commit_hook_failure: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalHookReentry {
    pub slug: String,
    pub prompt: String,
}

impl TurnEndState {
    /// INVARIANT: A coding-agent turn end. Its re-entry facts count only when the turn
    /// completed: never after a user Stop, which means stop.
    pub fn at_session_idle(
        read_decided: bool,
        completed: bool,
        facts: SessionFacts,
        ceiling: Option<CeilingCrossing>,
    ) -> Self {
        Self {
            read_decided,
            session: completed.then_some(facts),
            ceiling,
            proposal_hook: None,
            auto_commit_hook_failure: None,
        }
    }

    pub fn with_auto_commit_hook_failure(mut self, reason: Option<String>) -> Self {
        if self.session.is_some() {
            self.auto_commit_hook_failure = reason;
        }
        self
    }

    pub fn with_proposal_hook(mut self, hook: Option<ProposalHookReentry>) -> Self {
        if self
            .session
            .as_ref()
            .and_then(|s| s.head.as_deref())
            .is_some_and(|head| !head.is_empty())
        {
            self.proposal_hook = hook;
        }
        self
    }

    pub fn unmet(&self) -> Vec<TurnEndRequirement> {
        let mut unmet = Vec::new();
        if !self.read_decided {
            unmet.push(TurnEndRequirement::ReadDecision);
        }
        if let Some(crossing) = self.ceiling {
            unmet.push(TurnEndRequirement::CeilingHandoff(crossing));
        }
        if self.auto_commit_hook_failure.is_some() {
            unmet.push(TurnEndRequirement::AutoCommitHookFailure);
        }
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.approved_plan_unstarted)
        {
            unmet.push(TurnEndRequirement::StartApprovedPlan);
        }
        if let Some(hold) = self.session.as_ref().and_then(|s| s.held) {
            unmet.push(TurnEndRequirement::Reentry(hold));
        }
        if self.proposal_hook.is_some() {
            unmet.push(TurnEndRequirement::ProposalHook);
        }
        unmet
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DueReentry {
    Ceiling(CeilingCrossing),
    ApprovedPlan,
    AutoCommitHookFailure(String),
    Hold(ProposalHold),
    ProposalHook {
        hook: ProposalHookReentry,
        head: String,
    },
}

/// INVARIANT: What each re-entry last sent the agent back for.
///
/// Held for the session's life. The ceiling and the approved plan each send
/// once. Each kind of hold
/// sends at most once per branch HEAD: an agent that ignores one ends its turn
/// rather than looping, and new commits earn a new one. The plan and the
/// harden keep separate keys, so settling the plan still lets the harden ask
/// through at the same HEAD.
#[derive(Debug, Default)]
pub struct ReentryLedger {
    ceiling_sent: bool,
    approved_plan_sent: bool,
    auto_commit_hook_failure_sent: bool,
    plan: Option<String>,
    hardening: Option<String>,
    proposal_hooks: std::collections::HashSet<(String, String)>,
}

impl ReentryLedger {
    fn slot(&mut self, hold: ProposalHold) -> Option<&mut Option<String>> {
        match hold {
            ProposalHold::Plan(PlanHold::PlanOnlyAwaitingApproval)
            | ProposalHold::IntegratedIntoParent
            | ProposalHold::CarriedBySuccessor => None,
            ProposalHold::Plan(_) => Some(&mut self.plan),
            ProposalHold::HardeningMissing => Some(&mut self.hardening),
        }
    }

    pub fn would_send(&self, hold: ProposalHold, head: &str) -> bool {
        let slot = match hold {
            ProposalHold::Plan(PlanHold::PlanOnlyAwaitingApproval)
            | ProposalHold::IntegratedIntoParent
            | ProposalHold::CarriedBySuccessor => return false,
            ProposalHold::Plan(_) => &self.plan,
            ProposalHold::HardeningMissing => &self.hardening,
        };
        slot.as_deref() != Some(head)
    }

    pub fn hold_reentry(
        &self,
        head: &str,
        withheld: bool,
        integrated: bool,
    ) -> crate::engine::change_ops::HoldReentry {
        crate::engine::change_ops::HoldReentry {
            plan: !withheld && self.would_send(ProposalHold::Plan(PlanHold::Missing), head),
            hardening: !withheld
                && !integrated
                && self.would_send(ProposalHold::HardeningMissing, head),
        }
    }

    pub fn take_due(&mut self, state: &TurnEndState) -> Option<DueReentry> {
        let head = state
            .session
            .as_ref()
            .and_then(|s| s.head.clone())
            .unwrap_or_default();
        state
            .unmet()
            .into_iter()
            .find_map(|requirement| match requirement {
                TurnEndRequirement::ReadDecision => None,
                TurnEndRequirement::CeilingHandoff(crossing) => (!self.ceiling_sent).then(|| {
                    self.ceiling_sent = true;
                    DueReentry::Ceiling(crossing)
                }),
                TurnEndRequirement::AutoCommitHookFailure => {
                    let reason = state.auto_commit_hook_failure.as_ref()?;
                    (!self.auto_commit_hook_failure_sent).then(|| {
                        self.auto_commit_hook_failure_sent = true;
                        DueReentry::AutoCommitHookFailure(reason.clone())
                    })
                }
                TurnEndRequirement::StartApprovedPlan => (!self.approved_plan_sent).then(|| {
                    self.approved_plan_sent = true;
                    DueReentry::ApprovedPlan
                }),
                TurnEndRequirement::Reentry(hold) => self.would_send(hold, &head).then(|| {
                    *self.slot(hold).expect("a due hold has a slot") = Some(head.clone());
                    DueReentry::Hold(hold)
                }),
                TurnEndRequirement::ProposalHook => {
                    let hook = state.proposal_hook.as_ref()?;
                    self.proposal_hooks
                        .insert((hook.slug.clone(), head.clone()))
                        .then(|| DueReentry::ProposalHook {
                            hook: hook.clone(),
                            head: head.clone(),
                        })
                }
            })
    }

    /// INVARIANT: Reset on a new independent turn, not on an auto-commit repair turn.
    pub fn reset_auto_commit_hook_failure(&mut self) {
        self.auto_commit_hook_failure_sent = false;
    }

    pub fn forget(&mut self, due: DueReentry) {
        match due {
            DueReentry::AutoCommitHookFailure(_) => self.reset_auto_commit_hook_failure(),
            DueReentry::Ceiling(_) => self.ceiling_sent = false,
            DueReentry::ApprovedPlan => self.approved_plan_sent = false,
            DueReentry::ProposalHook { hook, head } => {
                self.proposal_hooks.remove(&(hook.slug, head));
            }
            DueReentry::Hold(hold) => {
                if let Some(slot) = self.slot(hold) {
                    *slot = None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle(completed: bool, head: &str) -> TurnEndState {
        TurnEndState::at_session_idle(
            true,
            completed,
            SessionFacts {
                head: Some(head.into()),
                ..SessionFacts::default()
            },
            None,
        )
        .with_auto_commit_hook_failure(Some("hook refused".into()))
    }

    #[test]
    fn auto_commit_reentry_is_due_once_even_when_the_repair_changes_head() {
        let mut ledger = ReentryLedger::default();
        let state = idle(true, "initial-head");
        assert_eq!(state.unmet(), [TurnEndRequirement::AutoCommitHookFailure]);
        assert_eq!(
            ledger.take_due(&state),
            Some(DueReentry::AutoCommitHookFailure("hook refused".into())),
        );
        assert_eq!(ledger.take_due(&idle(true, "repaired-head")), None);
        ledger.reset_auto_commit_hook_failure();
        assert!(ledger.take_due(&state).is_some());
    }

    #[test]
    fn auto_commit_reentry_is_not_owed_after_an_incomplete_turn() {
        let state = idle(false, "head");
        assert!(state.unmet().is_empty());
        assert_eq!(ReentryLedger::default().take_due(&state), None);
    }

    #[test]
    fn an_undelivered_auto_commit_reentry_can_be_forgotten() {
        let mut ledger = ReentryLedger::default();
        let state = idle(true, "head");
        let due = ledger.take_due(&state).unwrap();
        ledger.forget(due.clone());
        assert_eq!(ledger.take_due(&state), Some(due));
    }
}
