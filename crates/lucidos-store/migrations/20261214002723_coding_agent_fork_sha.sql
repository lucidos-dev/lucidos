ALTER TABLE thread_summaries
    ADD COLUMN IF NOT EXISTS coding_agent_fork_sha text;
