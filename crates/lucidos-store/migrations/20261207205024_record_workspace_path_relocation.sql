ALTER TABLE repositories ADD COLUMN path_relocated BOOLEAN NOT NULL DEFAULT FALSE;

CREATE TABLE workspace_path_relocations (
    target TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    historical_sequence BIGINT NOT NULL CHECK (historical_sequence >= 0)
);
