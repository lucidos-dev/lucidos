-- Match the drawable predicate in get_thread_events_page, even with a generic cursor plan.
CREATE INDEX idx_events_thread_drawable_created_seq
    ON events (thread_id, created DESC, sequence DESC)
    WHERE NOT (event_type = 'ContextCaptured'
               AND payload->>'purpose' IS NOT NULL AND payload->>'purpose' <> 'turn')
      AND event_type <> 'ModelCallFailed';

-- Keep each archive branch ordered by creation time without scanning the other branch.
CREATE INDEX idx_thread_summaries_archived_without_response
    ON thread_summaries (created_at DESC)
    WHERE archive_state = 'archived' AND has_response = FALSE;

CREATE INDEX idx_thread_summaries_archived_responses
    ON thread_summaries (created_at DESC)
    WHERE archive_state = 'archived' AND has_response = TRUE;

-- Keep the facet scan to app folders and cover both fields it reads.
CREATE INDEX idx_thread_summaries_app_facets
    ON thread_summaries (coding_agent_folder, last_activity DESC)
    WHERE coding_agent_kind = 'app' AND coding_agent_folder LIKE '%/data/apps/%';
