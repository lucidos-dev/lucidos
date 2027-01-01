-- The triage family query and the pending-question readers ask whether a
-- thread holds an unanswered question. With no index on the asked side, the
-- planner anti-joins every question event in the workspace on each run. This
-- mirrors events_user_question_answered_unique, so each check is two probes.
CREATE INDEX IF NOT EXISTS idx_events_user_question_asked
  ON events (thread_id, (payload->>'tool_use_id'))
  WHERE event_type = 'UserQuestionAsked';

-- The same query asks whether a thread ever proposed or holds an open change.
-- Without this index each run scans the whole changes table.
CREATE INDEX IF NOT EXISTS idx_changes_thread_id
  ON changes (thread_id);
