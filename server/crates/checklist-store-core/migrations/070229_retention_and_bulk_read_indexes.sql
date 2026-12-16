-- CL-691 batches B1 and B5: targeted partial and composite indexes for closed-ticket
-- retention ownership/object proofs, missing-object capture selection, media deletion
-- history, and project export bulk reads. Every index is small or partial on <= 245 k
-- rows (no build touches 4.1 M backup_capture_locators, 2.3 M backup_objects, or 1.7 M
-- storage_job_items), keeping migration execution well within the CL-697 ceiling.
SET LOCAL search_path TO checklist, pg_catalog;
SET LOCAL maintenance_work_mem = '256MB';

-- B1 / F17: index-driven ticket ownership walks in `owned.sql` without requiring `family`.
CREATE INDEX workflow_records_task_idx
    ON workflow_records (project_id, task_id, id)
    WHERE task_id IS NOT NULL;

CREATE INDEX workflow_records_parent_scope_idx
    ON workflow_records (project_id, parent_id, id)
    WHERE parent_id IS NOT NULL;

CREATE INDEX human_requests_task_idx
    ON human_requests (project_id, task_id, id)
    WHERE task_id IS NOT NULL;

CREATE INDEX handoffs_task_idx
    ON handoffs (project_id, task_id, id);

-- B1 / F17: exact ticket-scoped lookup for `ignored_sources()` and `scrub_ticket_records()`.
CREATE INDEX object_references_ticket_idx
    ON object_references (project_id, ticket_id)
    WHERE ticket_id IS NOT NULL;

-- B1 / F8: eliminate per-object correlated Seq Scan on `transfer_grants` in `objects.sql`.
CREATE INDEX transfer_grants_get_object_idx
    ON transfer_grants (object_id, expires_at)
    WHERE method = 'GET';

-- B1 + B5 / F19: only ~3.5 % of operations carry an intent; skip the 96.5 % with none
-- in purge `receipts::projections` and media-deletion `history::selection`.
CREATE INDEX operations_intent_idx
    ON operations (id)
    WHERE intent IS NOT NULL OR intent_payload_id IS NOT NULL;

-- B5 / F18: active source_capture/manifest links for missing-object inventory & settlement.
CREATE INDEX object_references_capture_idx
    ON object_references (
        project_id,
        ((CASE WHEN ref_kind = 'source_capture' THEN ref_id::text
               ELSE split_part(representation, ':', 1) END) COLLATE "C"),
        representation,
        object_id
    )
    WHERE active AND ref_kind IN ('source_capture', 'manifest');

-- B5 / F19: media_* events for media-deletion history without scanning all monthly partitions.
CREATE INDEX events_media_kind_idx
    ON events (project_id, seq)
    WHERE starts_with(kind, 'media_') AND kind <> 'media_history_redacted';

-- B5 / F20: media-attachment-owner storage jobs for project export without scanning 27 k jobs.
CREATE INDEX storage_jobs_media_owner_idx
    ON storage_jobs (project_id, id)
    WHERE kind = 'media_attachment_owner'
       OR (kind = 'attachment_import' AND jsonb_typeof(details->'attachment_owner_id') = 'string');
