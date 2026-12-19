async fn spawn_cc_parent_with_n_running_cc_children(bus: &EventBus, n: usize) -> (Uuid, Vec<Uuid>) {
    let parent_id = Uuid::new_v4();
    emit_cc_message_received(bus, parent_id, None, "parent").await;
    emit_cc_session_started(bus, parent_id).await;

    let children: Vec<Uuid> = (0..n).map(|_| Uuid::new_v4()).collect();
    for &child_id in &children {
        emit_cc_message_received(bus, child_id, Some(parent_id), "sub").await;
        emit_cc_session_started(bus, child_id).await;
    }
    (parent_id, children)
}

async fn read_blocking_descendant_count(pool: &PgPool, thread_id: Uuid) -> i32 {
    sqlx::query_scalar(
        "SELECT blocking_descendant_count FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn drain_aggregate_broadcasts(
    rx: &mut tokio::sync::broadcast::Receiver<EmittedEvent>,
) -> Vec<(Uuid, String, Option<crate::core::store::ThreadAggregate>)> {
    let mut out = Vec::new();
    while let Ok(emitted) = rx.try_recv() {
        if let BusEvent::Thread {
            thread_id, event, ..
        } = &emitted.typed
        {
            out.push((
                *thread_id,
                event.event_type().to_string(),
                emitted.aggregate.clone(),
            ));
        }
    }
    out
}

async fn emit_cc_recovery_pair(bus: &EventBus, child_id: Uuid) {
    bus.emit(BusEvent::Thread {
        thread_id: child_id,
        event: ThreadEvent::ResponseAborted {
            text: String::new(),
            images: vec![],
            model: None,
            reasoning_effort: None,
            cause: crate::engine::thread_events::AbortCause::RecoveryAfterRestart,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id: child_id,
        event: ThreadEvent::CodingAgentIdled {
            has_changes: false,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: None,
            coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
            reason: Some(
                crate::engine::continuation_reason::ENGINE_RESTART_INTERRUPT_REASON.to_string(),
            ),
            worktree_path: None,
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}
