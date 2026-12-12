-- A review sub-thread is a read-only coding-agent sub-thread spawned to review
-- a frozen commit range (<base>...<head>). It never allocates a branch, skips
-- plan/harden gates and change proposals, and never enters Review or Blocked.

ALTER TABLE thread_summaries
    ADD COLUMN coding_agent_review BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN review_base_sha TEXT,
    ADD COLUMN review_head_sha TEXT,
    ADD CONSTRAINT thread_summaries_review_range_check CHECK (
        (NOT coding_agent_review AND review_base_sha IS NULL AND review_head_sha IS NULL)
        OR (
            coding_agent_review
            AND review_base_sha IS NOT NULL AND review_base_sha <> ''
            AND review_head_sha IS NOT NULL AND review_head_sha <> ''
        )
    );
