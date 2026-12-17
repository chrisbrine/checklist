-- Pre-deploy online index helper for migration 070230 (CL-691 batch B4 / CL-697).
--
-- Run as the migration/owner role outside a transaction block BEFORE taking the
-- upgrade fence so the multi-million-row index builds (`backup_capture_locators`
-- ~4.1 M rows, `storage_job_items` ~1.7 M rows, `commands` ~115 k rows)
-- complete online without holding a SHARE lock or spending the 20 s fence budget.
-- Every statement is idempotent (`IF NOT EXISTS`), and migration 070230 repeats
-- the same definitions with `IF NOT EXISTS` (no-op in < 5 ms once pre-built).
--
-- Example:
--   psql -v ON_ERROR_STOP=1 -f deploy/nalgrove/pre-070230-concurrent-indexes.sql
SET maintenance_work_mem = '256MB';

CREATE INDEX CONCURRENTLY IF NOT EXISTS backup_capture_locators_object_id_idx
    ON checklist.backup_capture_locators (object_id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS storage_job_items_object_id_idx
    ON checklist.storage_job_items (object_id)
    WHERE object_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS commands_media_redaction_job_idx
    ON checklist.commands (media_redaction_job_id)
    WHERE media_redaction_job_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS commands_payload_id_idx
    ON checklist.commands (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS commands_project_id_idx
    ON checklist.commands (project_id)
    WHERE project_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS reservation_path_prefixes_reservation_idx
    ON checklist.reservation_path_prefixes (project_id, attempt_id, ordinal, storage_id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS operations_intent_payload_id_idx
    ON checklist.operations (intent_payload_id)
    WHERE intent_payload_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS operations_project_id_idx
    ON checklist.operations (project_id)
    WHERE project_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS operations_error_command_fk_idx
    ON checklist.operations (principal, error_command_id, error_receipt_kind)
    WHERE error_command_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS storage_jobs_last_backup_proof_order_idx
    ON checklist.storage_jobs (last_backup_proof_order)
    WHERE last_backup_proof_order IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS storage_jobs_legacy_payload_id_idx
    ON checklist.storage_jobs (legacy_payload_id)
    WHERE legacy_payload_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS storage_jobs_parent_command_idx
    ON checklist.storage_jobs (parent_principal, parent_command_id)
    WHERE parent_command_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS auth_tokens_issuer_id_idx
    ON checklist.auth_tokens (issuer_id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS messages_owner_proof_id_idx
    ON checklist.messages (owner_proof_id)
    WHERE owner_proof_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS auth_challenges_enrollment_idx
    ON checklist.auth_challenges (enrollment_id, enrollment_purpose)
    WHERE enrollment_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS auth_challenges_issuer_id_idx
    ON checklist.auth_challenges (issuer_id)
    WHERE issuer_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS auth_challenges_unused_expiry_idx
    ON checklist.auth_challenges (expires_at)
    WHERE used_at IS NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS storage_holds_object_id_idx
    ON checklist.storage_holds (object_id)
    WHERE object_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS storage_holds_attachment_id_idx
    ON checklist.storage_holds (project_id, attachment_id)
    WHERE attachment_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS transfer_grants_object_id_idx
    ON checklist.transfer_grants (object_id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS object_removal_intents_object_id_idx
    ON checklist.object_removal_intents (object_id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS uploads_object_id_idx
    ON checklist.uploads (object_id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS uploads_previous_object_id_idx
    ON checklist.uploads (previous_object_id)
    WHERE previous_object_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS workflow_records_payload_id_idx
    ON checklist.workflow_records (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS internal_receipts_payload_id_idx
    ON checklist.internal_receipts (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS manifests_payload_id_idx
    ON checklist.manifests (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS media_records_payload_id_idx
    ON checklist.media_records (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS project_revisions_payload_id_idx
    ON checklist.project_revisions (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS cleanup_previews_payload_id_idx
    ON checklist.cleanup_previews (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS import_records_payload_id_idx
    ON checklist.import_records (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS query_snapshots_payload_id_idx
    ON checklist.query_snapshots (payload_id)
    WHERE payload_id IS NOT NULL;
