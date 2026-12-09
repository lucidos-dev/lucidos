-- Rename persisted `thread_summaries.source = 'claude_code'` rows to
-- `'coding_agent'` so the database column reflects the role-level concept
-- (matching `20260516135012_rename_is_cc_to_is_coding_agent.sql`).
UPDATE thread_summaries
SET source = 'coding_agent'
WHERE source = 'claude_code';
