use super::*;
use crate::core::changes::ChangeStatus;
use crate::engine::event_bus::EventBus;
use crate::engine::types::ChangeClaim;

const BRING_BACK_UNREADABLE: &str =
    "Lucidos could not read this change's branch work, so it stays set aside. Try again.";

impl LandingServiceImpl {
    pub async fn set_aside_change(
        &self,
        change_id: Uuid,
        hold_id: Option<Uuid>,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // INVARIANT: Held across the read and the emit, so an apply cannot start between.
        let _claim = self
            .apply_claims
            .try_claim_as(change_id, super::apply_claim::ApplyClaimKind::SetAside)
            .ok_or(super::apply_claim::APPLY_IN_PROGRESS_MESSAGE)?;
        if crate::engine::landing_lane::handoff_started(self.pool(), change_id).await? {
            return Err(crate::engine::landing_lane::HELD_BY_LANDER.into());
        }
        let change = self
            .changes()
            .get_by_id(change_id)
            .await?
            .ok_or("Change not found")?;
        match change.status() {
            ChangeStatus::Pending => {}
            ChangeStatus::SetAside => return Ok(()),
            status => return Err(format!("Change is already {status}").into()),
        }
        if change.merge_worktree().is_some() {
            return Err(MERGE_OWNED_BY_RESOLVER_MESSAGE.into());
        }
        if let Some(thread_id) = change.thread_id {
            match self.engine().change_claim_holder(thread_id).await {
                Some(ChangeClaim::Apply) => return Err("This change is being applied".into()),
                Some(ChangeClaim::Discard) => return Err("This change is being discarded".into()),
                None => {}
            }
        }
        let hold_id = match (hold_id, change.thread_id) {
            (None, Some(thread_id)) => {
                crate::engine::thread_hold::hold_for_set_aside(
                    &self.event_bus,
                    thread_id,
                    actor.clone(),
                )
                .await?
            }
            (hold_id, _) => hold_id,
        };
        emit_change_status(
            &self.event_bus,
            change.thread_id.unwrap_or(change_id),
            crate::engine::thread_events::ThreadEvent::ChangeSetAside {
                change_id: change_id.to_string(),
                hold_id,
            },
            actor,
        )
        .await?;
        // INVARIANT: A queued Apply All member that leaves `pending` must end its turn in
        // the batch, or the driver waits on an apply that never starts.
        self.notify_apply_all(crate::engine::apply_all_driver::ApplyAllDriveMsg::Failed(
            change_id,
            crate::engine::apply_all_driver::WITHDRAWN_MEMBER_REASON.to_string(),
        ));
        self.notify_landing_lane(crate::engine::landing_lane::LaneMsg::Withdrawn(
            change_id,
            crate::engine::thread_events::UnqueueReason::SetAside,
        ));
        self.broadcast_changes_updated().await;
        Ok(())
    }

    pub async fn bring_back_change(
        &self,
        change_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let change = self
            .changes()
            .get_by_id(change_id)
            .await?
            .ok_or("Change not found")?;
        match change.status() {
            ChangeStatus::SetAside => {}
            ChangeStatus::Pending => return Ok(()),
            status => return Err(format!("Change is already {status}").into()),
        }
        if change.incomplete {
            let thread_id = change
                .thread_id
                .ok_or("A set-aside change with no thread")?;
            // INVARIANT: Read the branch before withdrawing, so a git failure leaves the
            // row where the user can still bring it back. A branch with no
            // work left reads fine: its row goes, and nothing is proposed.
            let repo_root = Path::new(&change.repo_root);
            if let Err(e) =
                crate::engine::git_ops::branch_changed_files_checked(repo_root, &change.branch_name)
                    .await
            {
                log_legacy!("[Changes] Bring back of {}: {}", change_id, e);
                return Err(BRING_BACK_UNREADABLE.into());
            }
            let finished = withdraw_for_redecision(
                &self.pool,
                &self.event_bus,
                thread_id,
                change_id,
                actor.clone(),
            )
            .await?;
            let engine = self.engine();
            engine
                .agent_host()
                .redecide_branch_work(
                    &engine,
                    thread_id,
                    &change.branch_name,
                    repo_root,
                    actor,
                    finished,
                )
                .await?;
            self.broadcast_changes_updated().await;
            return Ok(());
        }
        emit_change_status(
            &self.event_bus,
            change.thread_id.unwrap_or(change_id),
            crate::engine::thread_events::ThreadEvent::ChangeBroughtBack {
                change_id: change_id.to_string(),
            },
            actor,
        )
        .await?;
        self.broadcast_changes_updated().await;
        Ok(())
    }
}

pub(crate) async fn withdraw_for_redecision(
    pool: &sqlx::PgPool,
    bus: &EventBus,
    thread_id: Uuid,
    change_id: Uuid,
    actor: Option<MessageOrigin>,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    emit_change_status(
        bus,
        thread_id,
        crate::engine::thread_events::ThreadEvent::ChangeWithdrawn {
            change_id: change_id.to_string(),
        },
        actor,
    )
    .await?;
    Ok(
        crate::engine::coding_turn_end::last_turn_end(pool, thread_id).await
            == Some(crate::engine::coding_turn_end::TurnEnd::Finished),
    )
}

async fn emit_change_status(
    bus: &EventBus,
    thread_id: Uuid,
    event: crate::engine::thread_events::ThreadEvent,
    actor: Option<MessageOrigin>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let name = event.event_type();
    bus.emit(crate::engine::event_bus::BusEvent::Thread {
        thread_id,
        event,
        meta: crate::engine::thread_events::EventMeta::with_actor(actor),
    })
    .await
    .map_err(|e| format!("could not record {name}: {e}"))?;
    Ok(())
}
