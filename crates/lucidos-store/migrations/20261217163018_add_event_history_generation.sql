CREATE INDEX idx_events_type_sequence ON events (event_type, sequence);

CREATE TABLE event_history_generation (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    generation bigint NOT NULL DEFAULT 0
);
INSERT INTO event_history_generation DEFAULT VALUES;

CREATE FUNCTION advance_event_history_generation() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    UPDATE public.event_history_generation SET generation = generation + 1 WHERE singleton;
    RETURN NULL;
END
$$;
REVOKE EXECUTE ON FUNCTION advance_event_history_generation() FROM PUBLIC;

CREATE TRIGGER events_history_generation
AFTER UPDATE OR DELETE OR TRUNCATE ON events
FOR EACH STATEMENT EXECUTE FUNCTION advance_event_history_generation();

CREATE TRIGGER credentials_history_generation
AFTER INSERT OR UPDATE OR DELETE OR TRUNCATE ON credentials
FOR EACH STATEMENT EXECUTE FUNCTION advance_event_history_generation();

CREATE TRIGGER oauth_accounts_history_generation
AFTER INSERT OR UPDATE OR DELETE OR TRUNCATE ON oauth_accounts
FOR EACH STATEMENT EXECUTE FUNCTION advance_event_history_generation();

CREATE TRIGGER environment_variables_history_generation
AFTER INSERT OR UPDATE OR DELETE OR TRUNCATE ON environment_variables
FOR EACH STATEMENT EXECUTE FUNCTION advance_event_history_generation();
