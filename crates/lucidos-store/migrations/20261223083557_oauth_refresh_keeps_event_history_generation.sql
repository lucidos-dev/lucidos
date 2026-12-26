DROP TRIGGER oauth_accounts_history_generation ON oauth_accounts;

CREATE TRIGGER oauth_accounts_history_generation
AFTER INSERT OR DELETE OR TRUNCATE ON oauth_accounts
FOR EACH STATEMENT EXECUTE FUNCTION advance_event_history_generation();
