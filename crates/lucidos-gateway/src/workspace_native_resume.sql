-- Read only the native resume bindings, not conversation content. These
-- selectors mirror session_queries, lookup_pinned_cc_config_dir, and
-- lookup_latest_cc_session_id_for_config_dir. A waiting card also carries its
-- own explicit resume token and cwd, even before the first idle.
-- This runs before the engine's event rename migrations on an older database.
WITH relevant AS (
    SELECT thread_id, sequence, payload,
           CASE event_type WHEN 'ClaudeCodeIdled' THEN 'CodingAgentIdled'
                           WHEN 'CCSettingsChanged' THEN 'CodingAgentSettingsChanged'
                           WHEN 'UserQuestionQueued' THEN 'UserQuestionAsked'
                           ELSE event_type END AS event_type,
           coalesce(payload->>'coding_agent', payload->>'agent', 'claude-code') AS backend,
           nullif(payload->>'cc_session_id', '') AS sid
    FROM public.events
    WHERE thread_id IS NOT NULL
      AND event_type IN ('CodingAgentIdled', 'CodingAgentSettingsChanged',
                         'ClaudeCodeIdled', 'CCSettingsChanged',
                         'SessionEnded', 'SessionStarted', 'UserQuestionAsked',
                         'UserQuestionQueued', 'UserQuestionAnswered')
), stale AS (
    SELECT thread_id, max(sequence) AS cutoff FROM relevant
    WHERE event_type = 'SessionEnded' AND payload->>'reason' = 'stale_resume'
    GROUP BY thread_id
), pins AS (
    SELECT DISTINCT ON (thread_id) thread_id, sequence,
           payload->>'claude_config_dir' AS profile,
           payload->'claude_config_dir_explicit' AS explicit
    FROM relevant
    WHERE event_type IN ('CodingAgentIdled', 'CodingAgentSettingsChanged')
      AND nullif(payload->>'claude_config_dir', '') IS NOT NULL
    ORDER BY thread_id, sequence
), resumable AS (
    SELECT r.* FROM relevant r LEFT JOIN stale s USING (thread_id)
    WHERE r.sequence > coalesce(s.cutoff, 0) AND r.sid IS NOT NULL
), latest AS (
    SELECT DISTINCT ON (thread_id) thread_id, sequence
    FROM resumable
    WHERE event_type IN ('CodingAgentIdled', 'CodingAgentSettingsChanged')
      AND backend = 'claude-code'
    ORDER BY thread_id, sequence DESC
), pinned_latest AS (
    SELECT DISTINCT ON (r.thread_id) r.thread_id, r.sequence
    FROM resumable r JOIN pins p USING (thread_id)
    WHERE r.event_type = 'CodingAgentSettingsChanged' AND r.backend = 'claude-code'
      AND r.payload->>'claude_config_dir' = p.profile
    ORDER BY r.thread_id, r.sequence DESC
), picked AS (
    SELECT * FROM latest UNION SELECT * FROM pinned_latest UNION
    SELECT q.thread_id, q.sequence FROM resumable q
    WHERE q.event_type = 'UserQuestionAsked'
      AND coalesce((SELECT s.backend FROM relevant s WHERE s.thread_id = q.thread_id
                        AND s.event_type = 'SessionStarted' AND s.sequence < q.sequence
                    ORDER BY s.sequence DESC LIMIT 1), 'claude-code') = 'claude-code'
      AND NOT EXISTS (
          SELECT FROM relevant a WHERE a.thread_id = q.thread_id
            AND a.event_type = 'UserQuestionAnswered' AND a.sequence > q.sequence
            AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id'
      )
)
SELECT coalesce(json_agg(json_build_object(
    'thread_id', r.thread_id, 'session_id', r.sid, 'sequence', r.sequence,
    'title', summary.title,
    'pin_sequence', p.sequence, 'profile', p.profile, 'explicit', p.explicit,
    'bound_profile', binding.profile,
    'worktree', CASE WHEN r.event_type = 'UserQuestionAsked'
                     THEN r.payload->>'worktree_path' ELSE idle.path END,
    'app_id', start.app_id, 'exact_cwd', r.event_type = 'UserQuestionAsked'
) ORDER BY r.thread_id, r.sequence), '[]'::json)
FROM picked JOIN resumable r USING (thread_id, sequence)
LEFT JOIN pins p USING (thread_id)
LEFT JOIN public.thread_summaries summary ON summary.thread_id = r.thread_id
LEFT JOIN LATERAL (
    SELECT b.payload->>'claude_config_dir' AS profile FROM relevant b
    WHERE b.thread_id = r.thread_id AND b.sid = r.sid
      AND b.event_type = 'CodingAgentSettingsChanged' AND b.backend = 'claude-code'
      AND nullif(b.payload->>'claude_config_dir', '') IS NOT NULL
    ORDER BY b.sequence DESC LIMIT 1
) binding ON true
LEFT JOIN LATERAL (
    SELECT w.payload->>'worktree_path' AS path FROM relevant w
    WHERE w.thread_id = r.thread_id AND w.sid = r.sid AND w.event_type = 'CodingAgentIdled'
      AND w.backend = 'claude-code'
      AND nullif(w.payload->>'worktree_path', '') IS NOT NULL
    ORDER BY w.sequence DESC LIMIT 1
) idle ON true
LEFT JOIN LATERAL (
    SELECT s.payload->>'app_id' AS app_id FROM relevant s
    WHERE s.thread_id = r.thread_id AND s.event_type = 'SessionStarted' AND s.sequence < r.sequence
    ORDER BY s.sequence DESC LIMIT 1
) start ON true;
