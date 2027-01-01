ALTER TABLE thread_summaries
    ADD COLUMN review_cycle text,
    ADD COLUMN review_round bigint CHECK (review_round BETWEEN 1 AND 4294967295);
