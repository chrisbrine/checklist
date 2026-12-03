SET LOCAL search_path TO checklist, pg_catalog;

-- Preserve historical unfenced receipts. Only new live rows are deduplicated.
CREATE UNIQUE INDEX deliveries_live_copy_idx
    ON deliveries(project_id,message_id,recipient_session_id,recipient_generation)
    WHERE details @> '{"live_copy":true}';
CREATE INDEX deliveries_received_idx
    ON deliveries(recipient_session_id,project_id,message_id,id);
CREATE INDEX requests_pending_blocker_idx
    ON human_requests(project_id,task_id) WHERE blocking AND state='pending';

-- Compact JSON preserves the Swift envelope's byte bound and escaped Unicode.
ALTER TABLE messages ADD COLUMN content_source text
    CHECK (octet_length(content_source) <= 262144);
CREATE INDEX request_responses_coverage_idx
    ON request_responses(project_id,created_at,id)
    WHERE origin IN ('owner_verified','legacy_human') AND payload->>'action' IN ('send','answered');
