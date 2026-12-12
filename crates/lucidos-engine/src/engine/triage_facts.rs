use sqlx::PgPool;
use uuid::Uuid;

use crate::core::store::HAS_DRAFT_SQL;
use crate::engine::thread_lifecycle::{ChangeStateKind, ThreadStatus};
use crate::engine::triage_policy::{NeedFact, TriageFacts, TriggerRun};

#[derive(Debug, Clone)]
pub struct TriageRow {
    pub facts: TriageFacts,
    pub title: String,
    pub section: String,
    pub inbox_sub_threads: usize,
    pub pinned_sub_threads: usize,
    /// INVARIANT: The drawer's family root: the topmost ancestor below the home thread.
    /// An archived thread between the two does not split the family, because
    /// the drawer walks through it. Triage's own root stops at it.
    pub family_root: Uuid,
    pub family_pinned: bool,
    pub pinned_itself: bool,
}

impl TriageRow {
    pub fn counted_threads(&self) -> usize {
        1 + self.inbox_sub_threads
    }
}

pub enum TriageScope<'a> {
    Inbox { except: Option<Uuid> },
    Ids(&'a [Uuid]),
    CompletedIds(&'a [Uuid]),
    Descendants(Uuid),
}

const INBOX_ROOT_SQL: &str = "r.archive_state = 'inbox' AND r.state <> 'discarded' \
     AND NOT r.is_home \
     AND (r.parent_thread_id IS NULL OR NOT EXISTS ( \
         SELECT 1 FROM thread_summaries p \
         WHERE p.thread_id = r.parent_thread_id AND p.archive_state = 'inbox' \
           AND NOT p.is_home))";

fn shown_root_sql() -> String {
    format!("(t.state <> 'composing' OR {HAS_DRAFT_SQL})")
}

const PENDING_QUESTION_SQL: &str =
    "(t.hold IS NULL AND (t.status = 'waiting_for_user_answer' OR EXISTS ( \
     SELECT 1 FROM events q WHERE q.thread_id = t.thread_id \
       AND q.event_type = 'UserQuestionAsked' \
       AND NOT EXISTS (SELECT 1 FROM events a WHERE a.thread_id = q.thread_id \
         AND a.event_type = 'UserQuestionAnswered' \
         AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id'))))";

fn member_flags_sql() -> String {
    format!(
        "CASE WHEN t.archive_state = 'inbox' THEN {PENDING_QUESTION_SQL} ELSE FALSE END AS question, \
         CASE WHEN t.archive_state = 'inbox' THEN (t.coding_agent_change_state = '{proposed}' \
           OR EXISTS (SELECT 1 FROM changes ch WHERE ch.thread_id = t.thread_id \
             AND ch.status IN ('pending', 'set_aside'))) ELSE FALSE END AS pending_change, \
         t.archive_state = 'inbox' AND t.coding_agent_change_state = '{unproposed}' AS unproposed, \
         t.archive_state = 'inbox' AND {HAS_DRAFT_SQL} AS draft, \
         t.archive_state = 'inbox' AND t.status = 'failed' AS failed",
        proposed = ChangeStateKind::Proposed.as_str(),
        unproposed = ChangeStateKind::Unproposed.as_str(),
    )
}

const MEMBER_COLUMNS: [&str; 8] = [
    "archive_state",
    "is_saved",
    "status",
    "live_event_wait_count",
    "hold",
    "coding_agent_change_state",
    "compose_text",
    "compose_images",
];

fn member_columns(alias: &str) -> String {
    MEMBER_COLUMNS.map(|c| format!("{alias}.{c}")).join(", ")
}

/// INVARIANT: Index-driven for a small scope. `roots` is read once, and `fam`
/// carries every member column `m` reads. A re-join of `thread_summaries` by
/// id makes the planner scan the whole table.
fn query_sql(root_filter: &str, shown_filter: &str) -> String {
    let member_flags = member_flags_sql();
    let root_columns = member_columns("r");
    let child_columns = member_columns("c");
    format!(
        "WITH RECURSIVE roots AS MATERIALIZED ( \
           SELECT r.* FROM thread_summaries r WHERE {root_filter} \
         ), fam AS ( \
           SELECT r.thread_id AS root, r.thread_id, 0 AS depth, \
             r.archive_state = 'inbox' AS inbox_path, {root_columns} \
           FROM roots r \
           UNION ALL \
           SELECT fam.root, c.thread_id, fam.depth + 1, \
             fam.inbox_path AND c.archive_state = 'inbox', {child_columns} \
           FROM fam JOIN thread_summaries c ON c.parent_thread_id = fam.thread_id \
           WHERE c.state <> 'discarded' AND fam.depth < 64 \
         ), m AS ( \
           SELECT t.root, t.depth, t.inbox_path, t.is_saved, \
             t.archive_state = 'inbox' AND (t.status IN ('running', 'paused') \
               OR t.live_event_wait_count > 0) AS busy, \
             {member_flags}, \
             EXISTS (SELECT 1 FROM changes ch WHERE ch.thread_id = t.thread_id) AS ever_proposed \
           FROM fam t \
         ), sub AS ( \
           SELECT root, \
             bool_or(question) FILTER (WHERE depth = 0) AS question, \
             bool_or(pending_change) FILTER (WHERE depth = 0) AS pending_change, \
             bool_or(unproposed) FILTER (WHERE depth = 0) AS unproposed, \
             bool_or(draft) FILTER (WHERE depth = 0) AS draft, \
             COUNT(*) FILTER (WHERE depth > 0) AS sub_count, \
             COUNT(*) FILTER (WHERE depth > 0 AND inbox_path) AS inbox_sub_count, \
             COUNT(*) FILTER (WHERE depth > 0 AND inbox_path AND is_saved) AS pinned_sub_count, \
             bool_or(busy) FILTER (WHERE depth > 0) AS sub_busy, \
             bool_or(question) FILTER (WHERE depth > 0) AS sub_question, \
             bool_or(pending_change) FILTER (WHERE depth > 0) AS sub_change, \
             bool_or(unproposed) FILTER (WHERE depth > 0) AS sub_unproposed, \
             bool_or(draft) FILTER (WHERE depth > 0) AS sub_draft, \
             bool_or(failed) FILTER (WHERE depth > 0) AS sub_failed, \
             bool_or(ever_proposed) AS ever_proposed \
           FROM m GROUP BY root \
         ), up AS ( \
           SELECT r.thread_id AS root, r.thread_id AS node, 0 AS hops FROM roots r \
           UNION ALL \
           SELECT up.root, p.thread_id, up.hops + 1 \
           FROM up JOIN thread_summaries n ON n.thread_id = up.node \
           JOIN thread_summaries p ON p.thread_id = n.parent_thread_id \
           WHERE NOT p.is_home AND up.hops < 64 \
         ), top AS ( \
           SELECT DISTINCT ON (root) root, node AS family_root \
           FROM up ORDER BY root, hops DESC \
         ) \
         SELECT t.thread_id, t.title, t.archive_state, t.status, t.is_saved, \
           sub.question, sub.pending_change, sub.unproposed, sub.draft, \
           t.has_response, \
           COALESCE(sub.ever_proposed, FALSE) AS ever_proposed, \
           COALESCE(sub.sub_count, 0) AS sub_count, \
           COALESCE(sub.inbox_sub_count, 0) AS inbox_sub_count, \
           COALESCE(sub.pinned_sub_count, 0) AS pinned_sub_count, \
           top.family_root, fr.is_saved AS family_pinned, \
           t.live_event_wait_count::bigint AS live_waits, \
           COALESCE(sub.sub_busy, FALSE) AS sub_busy, \
           COALESCE(sub.sub_question, FALSE) AS sub_question, \
           COALESCE(sub.sub_change, FALSE) AS sub_change, \
           COALESCE(sub.sub_unproposed, FALSE) AS sub_unproposed, \
           COALESCE(sub.sub_draft, FALSE) AS sub_draft, \
           COALESCE(sub.sub_failed, FALSE) AS sub_failed, \
           EXTRACT(EPOCH FROM now() - t.last_activity)::bigint AS idle_secs, \
           CASE WHEN t.source = 'trigger' AND t.trigger_id IS NOT NULL \
                     AND t.parent_thread_id IS NULL THEN t.trigger_id END AS run_of, \
           COALESCE(t.trigger_name, '') AS trigger_name, \
           NOT EXISTS (SELECT 1 FROM thread_summaries o \
             WHERE o.trigger_id = t.trigger_id AND o.source = 'trigger' \
               AND o.parent_thread_id IS NULL AND o.state <> 'discarded' \
               AND o.created_at > t.created_at) AS newest_run \
         FROM roots t JOIN sub ON sub.root = t.thread_id \
         JOIN top ON top.root = t.thread_id \
         JOIN thread_summaries fr ON fr.thread_id = top.family_root \
         WHERE {shown_filter} \
         ORDER BY t.last_activity DESC"
    )
}

pub async fn load(pool: &PgPool, scope: TriageScope<'_>) -> Result<Vec<TriageRow>, sqlx::Error> {
    let rows: Vec<sqlx::postgres::PgRow> = match scope {
        TriageScope::Inbox { except } => {
            let filter = format!("{INBOX_ROOT_SQL} AND r.thread_id IS DISTINCT FROM $1");
            sqlx::query(&query_sql(&filter, &shown_root_sql()))
                .bind(except)
                .fetch_all(pool)
                .await?
        }
        TriageScope::Descendants(parent) => {
            let ids = descendant_ids(pool, parent).await?;
            sqlx::query(&query_sql(COMPLETED_ROOT_SQL, "TRUE"))
                .bind(ids)
                .fetch_all(pool)
                .await?
        }
        TriageScope::Ids(ids) => {
            sqlx::query(&query_sql("r.thread_id = ANY($1)", "TRUE"))
                .bind(ids)
                .fetch_all(pool)
                .await?
        }
        TriageScope::CompletedIds(ids) => {
            sqlx::query(&query_sql(COMPLETED_ROOT_SQL, "TRUE"))
                .bind(ids)
                .fetch_all(pool)
                .await?
        }
    };
    rows.iter().map(row_from).collect()
}

const COMPLETED_ROOT_SQL: &str =
    "r.thread_id = ANY($1) AND r.state <> 'discarded' AND NOT r.is_home";

/// INVARIANT: Recursive scope independent of inbox boundaries. UNION deduplicates members.
pub(crate) async fn descendant_ids(pool: &PgPool, parent: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "WITH RECURSIVE descendants AS ( \
             SELECT thread_id FROM thread_summaries WHERE parent_thread_id = $1 \
             UNION SELECT t.thread_id FROM thread_summaries t \
             JOIN descendants d ON t.parent_thread_id = d.thread_id \
         ) SELECT thread_id FROM descendants WHERE thread_id <> $1",
    )
    .bind(parent)
    .fetch_all(pool)
    .await
}

fn row_from(row: &sqlx::postgres::PgRow) -> Result<TriageRow, sqlx::Error> {
    use sqlx::Row as _;
    let flag = |name: &str| row.try_get::<bool, _>(name);
    let count = |name: &str| row.try_get::<i64, _>(name).map(|n| n.max(0) as usize);
    let sub_needs = [
        (flag("sub_question")?, NeedFact::Question),
        (flag("sub_change")?, NeedFact::PendingChange),
        (flag("sub_unproposed")?, NeedFact::UnproposedWork),
        (flag("sub_draft")?, NeedFact::Draft),
        (flag("sub_failed")?, NeedFact::FailedRun),
    ]
    .into_iter()
    .filter_map(|(holds, fact)| holds.then_some(fact))
    .collect();
    let status: String = row.try_get("status")?;
    let family_pinned = flag("family_pinned")?;
    let pinned_itself = flag("is_saved")?;
    let trigger = match row.try_get::<Option<String>, _>("run_of")? {
        Some(trigger_id) => Some(TriggerRun {
            trigger_id,
            trigger_name: row.try_get("trigger_name")?,
            is_newest: flag("newest_run")?,
        }),
        None => None,
    };
    Ok(TriageRow {
        facts: TriageFacts {
            thread_id: row.try_get("thread_id")?,
            status: ThreadStatus::parse(&status),
            is_pinned: pinned_itself || family_pinned,
            has_pending_question: flag("question")?,
            has_pending_change: flag("pending_change")?,
            has_unproposed_work: flag("unproposed")?,
            has_draft: flag("draft")?,
            has_output: flag("has_response")?,
            ever_proposed_change: flag("ever_proposed")?,
            sub_thread_count: row.try_get("sub_count")?,
            live_event_waits: row.try_get("live_waits")?,
            sub_thread_needs: sub_needs,
            sub_thread_busy: flag("sub_busy")?,
            idle_secs: row.try_get("idle_secs")?,
            trigger,
        },
        title: row
            .try_get::<Option<String>, _>("title")?
            .unwrap_or_default(),
        section: row.try_get("archive_state")?,
        inbox_sub_threads: count("inbox_sub_count")?,
        pinned_sub_threads: count("pinned_sub_count")?,
        family_root: row.try_get("family_root")?,
        family_pinned,
        pinned_itself,
    })
}
