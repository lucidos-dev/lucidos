-- The credential that the access guide saved for each origin address. The guide
-- replaces this row alone, and never one that the user made.
CREATE TABLE guided_origin_credentials (
    address TEXT PRIMARY KEY,
    credential_id UUID REFERENCES credentials(id) ON DELETE SET NULL
);
