CREATE TABLE raw_credential_grants (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    oauth_provider TEXT NOT NULL,
    subject_kind TEXT NOT NULL DEFAULT 'app' CHECK (subject_kind = 'app'),
    app_id TEXT NOT NULL,
    granted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    actor JSONB
);

CREATE UNIQUE INDEX raw_credential_grants_app_unique
    ON raw_credential_grants (oauth_provider, app_id)
    WHERE subject_kind = 'app';
