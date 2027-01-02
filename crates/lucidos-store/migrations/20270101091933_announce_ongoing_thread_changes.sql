-- INVARIANT: PostgreSQL delivers this empty notification only on commit and
-- folds identical notifications within one transaction. Follow the durable
-- inputs, not the events a particular writer happens to publish.
CREATE FUNCTION notify_ongoing_thread_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('ongoing_thread_changes', '');
    RETURN NULL;
END
$$;

CREATE TRIGGER ongoing_thread_summary_insert_delete
    AFTER INSERT OR DELETE ON thread_summaries
    FOR EACH ROW EXECUTE FUNCTION notify_ongoing_thread_change();

CREATE TRIGGER ongoing_thread_summary_update
    AFTER UPDATE ON thread_summaries
    FOR EACH ROW WHEN (OLD.summary_version IS DISTINCT FROM NEW.summary_version)
    EXECUTE FUNCTION notify_ongoing_thread_change();

CREATE TRIGGER ongoing_change_membership
    AFTER INSERT OR UPDATE OF id, thread_id, status, created_at OR DELETE ON changes
    FOR EACH ROW EXECUTE FUNCTION notify_ongoing_thread_change();

-- The unread-input check can change with no write to a summary row.
CREATE TRIGGER ongoing_input_insert
    AFTER INSERT ON events
    FOR EACH ROW WHEN (NEW.event_type IN ('MessageReceived', 'CodingAgentInputRead', 'QueuedMessageRemoved'))
    EXECUTE FUNCTION notify_ongoing_thread_change();

CREATE TRIGGER ongoing_input_update
    AFTER UPDATE ON events
    FOR EACH ROW WHEN (OLD.event_type IN ('MessageReceived', 'CodingAgentInputRead', 'QueuedMessageRemoved')
                    OR NEW.event_type IN ('MessageReceived', 'CodingAgentInputRead', 'QueuedMessageRemoved'))
    EXECUTE FUNCTION notify_ongoing_thread_change();

CREATE TRIGGER ongoing_input_delete
    AFTER DELETE ON events
    FOR EACH ROW WHEN (OLD.event_type IN ('MessageReceived', 'CodingAgentInputRead', 'QueuedMessageRemoved'))
    EXECUTE FUNCTION notify_ongoing_thread_change();
