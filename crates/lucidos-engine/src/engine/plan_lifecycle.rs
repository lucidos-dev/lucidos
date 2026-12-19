use super::event_bus::{BusEvent, EventBus};
use super::git_ops::{plan_blob_if_present, plan_version};
use super::thread_events::{EventMeta, PlanKind, PlanScope, ThreadEvent};
use uuid::Uuid;

/// INVARIANT: Serialize planning starts across engines. Retrying after an acknowledged or
/// interrupted request observes the committed event and does not start twice.
/// A kind switch or a completed approval/landing starts a new planning cycle.
pub async fn start(
    bus: &EventBus,
    thread_id: Uuid,
    kind: PlanKind,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut claim = bus.pool().begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(format!("plan-lifecycle:{thread_id}"))
        .execute(&mut *claim)
        .await?;
    let last: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT event_type, payload->>'kind' FROM events WHERE aggregate_id = $1 \
         AND event_type IN ('PlanStarted', 'PlanProposed', 'PlanApproved', 'ChangeApplied') \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id.to_string())
    .fetch_optional(&mut *claim)
    .await?;
    if last.as_ref().is_some_and(|(event, prior_kind)| {
        matches!(event.as_str(), "PlanStarted" | "PlanProposed")
            && prior_kind.as_deref() == Some(kind.as_str())
    }) {
        return Ok(());
    }
    let recorded = bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::PlanStarted { kind },
            meta: EventMeta::NONE,
        })
        .await?;
    if recorded.is_none() {
        return Err("planning start was refused".into());
    }
    claim.commit().await?;
    Ok(())
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

async fn lock_marker(
    bus: &EventBus,
    repo: &str,
    branch: &str,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    let mut claim = bus.pool().begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(format!("plan-marker:{repo}:{branch}"))
        .execute(&mut *claim)
        .await?;
    Ok(claim)
}

#[doc(hidden)]
pub async fn plan_blob(
    repo: &std::path::Path,
    branch: &str,
    path: &str,
) -> Result<String, Failure> {
    plan_blob_if_present(repo, branch, path)
        .await?
        .ok_or_else(|| "the plan must be committed on the marked branch".into())
}

async fn prior_implementation_approval(
    pool: &sqlx::PgPool,
    thread: Uuid,
    root: &str,
    path: &str,
    version: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    // INVARIANT: Only engine-checked approvals are sources. Every inheritance points
    // straight to the human approval, even across several generations.
    sqlx::query_scalar(
        "WITH RECURSIVE ancestors AS ( \
             SELECT thread_id, parent_thread_id FROM thread_summaries WHERE thread_id = $1 \
             UNION SELECT t.thread_id, t.parent_thread_id FROM thread_summaries t \
                    JOIN ancestors a ON a.parent_thread_id = t.thread_id \
         ), family AS ( \
             SELECT thread_id FROM ancestors WHERE parent_thread_id IS NULL \
             UNION SELECT t.thread_id FROM thread_summaries t \
                    JOIN family f ON t.parent_thread_id = f.thread_id \
         ) SELECT e.id FROM family f JOIN events e USING (thread_id) \
           WHERE e.event_type = 'PlanApproved' AND e.payload->>'kind' = 'implementation' \
             AND e.payload->>'scope' = 'implement' AND e.payload->>'repo_root' = $2 \
             AND e.payload->>'plan_path' = $3 AND e.payload->>'plan_version' = $4 \
             AND e.payload->>'inherited_from_event_id' IS NULL \
           ORDER BY e.created DESC, e.id DESC LIMIT 1",
    )
    .bind(thread)
    .bind(root)
    .bind(path)
    .bind(version)
    .fetch_optional(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn propose(
    bus: &EventBus,
    thread: Uuid,
    repo: &std::path::Path,
    branch: &str,
    path: &str,
    head: &str,
    reason: Option<&str>,
    kind: PlanKind,
) -> Result<bool, Failure> {
    let root = super::git_ops::canonical_repo_root(repo);
    let claim = lock_marker(bus, &root, branch).await?;
    let sha = plan_blob(repo, branch, path).await?;
    let (version, inherited) = if kind == PlanKind::Implementation {
        let version = plan_version(repo, &sha).await?;
        let inherited =
            prior_implementation_approval(bus.pool(), thread, &root, path, &version).await?;
        (Some(version), inherited)
    } else {
        (None, None)
    };
    let (event, state) = if let Some(origin) = inherited {
        (
            ThreadEvent::PlanApproved {
                kind: kind.into(),
                branch_name: Some(branch.into()),
                plan_path: path.into(),
                plan_sha: sha,
                scope: PlanScope::Implement,
                repo_root: Some(root.clone()),
                plan_version: version.clone(),
                inherited_from_event_id: Some(origin),
            },
            "planned",
        )
    } else {
        (
            ThreadEvent::PlanProposed {
                kind,
                plan_path: path.into(),
                plan_sha: sha,
                branch_name: branch.into(),
            },
            "proposed",
        )
    };
    let (branch, path, head, reason) = (
        branch.to_string(),
        path.to_string(),
        head.to_string(),
        reason.map(str::to_string),
    );
    // INVARIANT: The event timestamp binds the marker to the fact in this transaction.
    let event_type = event.event_type();
    if !bus.emit_with_mutation(thread, event, move |conn| Box::pin(async move {
        sqlx::query("INSERT INTO planned_branches (repo_root, branch_name, state, plan_path, reason, files, head_sha, kind, plan_version, planned_at) VALUES ($1, $2, $8, $3, $4, NULL, $5, $6, $10, (SELECT created FROM events WHERE thread_id = $7 AND event_type = $9 ORDER BY sequence DESC LIMIT 1)) ON CONFLICT (repo_root, branch_name) DO UPDATE SET state = EXCLUDED.state, plan_path = EXCLUDED.plan_path, reason = EXCLUDED.reason, files = NULL, head_sha = EXCLUDED.head_sha, kind = EXCLUDED.kind, planned_at = EXCLUDED.planned_at, plan_version = EXCLUDED.plan_version, carried_without_plan = FALSE")
            .bind(root).bind(branch).bind(path).bind(reason).bind(head).bind(kind.as_str()).bind(thread).bind(state).bind(event_type).bind(version.filter(|_| inherited.is_some())).execute(conn).await?;
        Ok(())
    })).await? { return Err("plan marking event was refused".into()); }
    claim.commit().await?;
    Ok(inherited.is_some())
}

/// INVARIANT: Check approval while holding the marker command lock; compare-and-swap
/// also refuses a concurrent legacy writer that does not hold that lock.
#[doc(hidden)]
pub async fn approve(
    bus: &EventBus,
    thread: Uuid,
    repo: &std::path::Path,
    branch: &str,
    plan_only: bool,
) -> Result<Option<super::git_ops::ApprovedPlan>, super::git_ops::PlanApprovalError> {
    use super::git_ops::{ApprovalTarget, ApprovedPlan, PlanApprovalError};
    let unreadable =
        |e: Failure| PlanApprovalError::Unreadable(sqlx::Error::Protocol(e.to_string()));
    let root = super::git_ops::canonical_repo_root(repo);
    let claim = lock_marker(bus, &root, branch)
        .await
        .map_err(PlanApprovalError::Unreadable)?;
    let marker: Option<(String, Option<String>, chrono::DateTime<chrono::Utc>)> = sqlx::query_as("SELECT kind, plan_path, planned_at FROM planned_branches WHERE repo_root = $1 AND branch_name = $2 AND state = 'proposed'")
        .bind(&root).bind(branch).fetch_optional(bus.pool()).await.map_err(PlanApprovalError::Unreadable)?;
    let Some((kind, Some(path), marked_at)) = marker else {
        return Ok(None);
    };
    let kind = match kind.as_str() {
        "design" => PlanKind::Design,
        "implementation" => PlanKind::Implementation,
        _ => return Err(PlanApprovalError::PlanChanged),
    };
    let target = if plan_only {
        ApprovalTarget::PlanForLater
    } else if kind == PlanKind::Design {
        ApprovalTarget::Design
    } else {
        ApprovalTarget::Implementation
    };
    super::git_ops::user_approved_plan_for(
        bus.pool(),
        repo,
        branch,
        Some(&thread.to_string()),
        target,
    )
    .await?;
    let sha = plan_blob(repo, branch, &path).await.map_err(unreadable)?;
    // INVARIANT: Resolve the marker's proposal before checking its owner. Filtering by
    // caller first would mistake another thread's modern proposal for legacy.
    let prior: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT thread_id, payload->>'plan_sha', payload->>'kind' FROM events \
         WHERE event_type = 'PlanProposed' AND payload->>'plan_path' = $1 \
         AND payload->>'branch_name' = $2 AND created = $3 ORDER BY sequence DESC LIMIT 1",
    )
    .bind(&path)
    .bind(branch)
    .bind(marked_at)
    .fetch_optional(bus.pool())
    .await
    .map_err(PlanApprovalError::Unreadable)?;
    if let Some((owner, revision, prior_kind)) = prior {
        if owner != thread || prior_kind != kind.as_str() {
            return Err(PlanApprovalError::PlanChanged);
        }
        if revision != sha
            && !super::git_ops::user_picked_plan_variant(
                bus.pool(),
                &thread.to_string(),
                repo,
                branch,
            )
            .await?
        {
            return Err(PlanApprovalError::PlanChanged);
        }
    }
    let plan_only = target != ApprovalTarget::Implementation;
    let version = if plan_only {
        None
    } else {
        Some(
            plan_version(repo, &sha)
                .await
                .map_err(|error| unreadable(error.into()))?,
        )
    };
    let event = ThreadEvent::PlanApproved {
        kind: kind.into(),
        branch_name: Some(branch.into()),
        plan_path: path.clone(),
        plan_sha: sha,
        scope: if plan_only {
            PlanScope::PlanOnly
        } else {
            PlanScope::Implement
        },
        repo_root: version.as_ref().map(|_| root.clone()),
        plan_version: version.clone(),
        inherited_from_event_id: None,
    };
    let branch = branch.to_string();
    let expected_path = path.clone();
    if !bus.emit_with_mutation(thread, event, move |conn| Box::pin(async move {
        let changed = sqlx::query("UPDATE planned_branches SET state = $3, planned_at = NOW(), plan_version = $7, carried_without_plan = FALSE WHERE repo_root = $1 AND branch_name = $2 AND state = 'proposed' AND planned_at = $4 AND plan_path = $5 AND kind = $6")
            .bind(root).bind(branch).bind(if plan_only { "plan_only" } else { "planned" }).bind(marked_at).bind(expected_path).bind(kind.as_str()).bind(version).execute(conn).await?;
        if changed.rows_affected() != 1 { return Err(sqlx::Error::Protocol("the plan marker changed during approval".into())); }
        Ok(())
    })).await.map_err(unreadable)? { return Err(PlanApprovalError::Unreadable(sqlx::Error::Protocol("plan approval event was refused".into()))); }
    claim
        .commit()
        .await
        .map_err(PlanApprovalError::Unreadable)?;
    Ok(Some(ApprovedPlan {
        plan_path: Some(path),
        plan_only,
    }))
}
