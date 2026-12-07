-- The predicate must match ARTIFACT_WRITE_EVENT_TYPES.
CREATE INDEX idx_events_artifact_write_path
    ON events ((COALESCE(payload->'data', payload)->>'artifact_path'))
    WHERE event_type IN ('ArtifactCreated', 'ArtifactUpdated', 'ArtifactImported');
