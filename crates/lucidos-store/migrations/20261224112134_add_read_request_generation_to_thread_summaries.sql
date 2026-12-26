-- Names the read request a sighting is for. Only the ThreadReadRequested
-- projection arm moves it, one step per request set. A sighting checks it
-- instead of summary_version, which any write moves. See the ADR on read
-- sightings naming their request.
ALTER TABLE thread_summaries
    ADD COLUMN read_request_generation BIGINT NOT NULL DEFAULT 0;
