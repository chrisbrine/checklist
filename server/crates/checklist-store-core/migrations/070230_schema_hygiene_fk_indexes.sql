-- CL-691 batch B4: schema hygiene — foreign-key / lookup indexes (F7) and
-- fast-path `fence_retention_reference()` refinement (F6).
--
-- F12 (`messages_pickup_order_idx`, `messages_conversation_idx`, etc.) and F13
-- (`sessions_live_machine_idx`) landed in migration 070228, and
-- `object_references_ticket_idx` landed in migration 070229. This migration adds
-- the remaining missing FK indexes on large child tables (>10 k rows in
-- production), every `payloads` FK owner read by `discard_unowned`, the `objects`
-- FK children read on object deletion and in `fence_retention_reference()`, and
-- the open `auth_challenges` index.
--
-- Every index uses `CREATE INDEX IF NOT EXISTS` so Nalgrove can pre-build the
-- large indexes online via `deploy/nalgrove/pre-070230-concurrent-indexes.sql`
-- (`CREATE INDEX CONCURRENTLY IF NOT EXISTS`) before the upgrade fence, keeping
-- this migration under 1 s during the CL-697 20 s fence while fresh and test
-- databases receive every index automatically.
SET LOCAL search_path TO checklist, pg_catalog;
SET LOCAL maintenance_work_mem = '256MB';

-- F7: large child tables (>10 k rows in production).
CREATE INDEX IF NOT EXISTS backup_capture_locators_object_id_idx
    ON checklist.backup_capture_locators (object_id);

CREATE INDEX IF NOT EXISTS storage_job_items_object_id_idx
    ON checklist.storage_job_items (object_id)
    WHERE object_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS commands_media_redaction_job_idx
    ON checklist.commands (media_redaction_job_id)
    WHERE media_redaction_job_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS commands_payload_id_idx
    ON checklist.commands (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS commands_project_id_idx
    ON checklist.commands (project_id)
    WHERE project_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS reservation_path_prefixes_reservation_idx
    ON checklist.reservation_path_prefixes (project_id, attempt_id, ordinal, storage_id);

CREATE INDEX IF NOT EXISTS operations_intent_payload_id_idx
    ON checklist.operations (intent_payload_id)
    WHERE intent_payload_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS operations_project_id_idx
    ON checklist.operations (project_id)
    WHERE project_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS operations_error_command_fk_idx
    ON checklist.operations (principal, error_command_id, error_receipt_kind)
    WHERE error_command_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS storage_jobs_last_backup_proof_order_idx
    ON checklist.storage_jobs (last_backup_proof_order)
    WHERE last_backup_proof_order IS NOT NULL;

CREATE INDEX IF NOT EXISTS storage_jobs_legacy_payload_id_idx
    ON checklist.storage_jobs (legacy_payload_id)
    WHERE legacy_payload_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS storage_jobs_parent_command_idx
    ON checklist.storage_jobs (parent_principal, parent_command_id)
    WHERE parent_command_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS auth_tokens_issuer_id_idx
    ON checklist.auth_tokens (issuer_id);

CREATE INDEX IF NOT EXISTS messages_owner_proof_id_idx
    ON checklist.messages (owner_proof_id)
    WHERE owner_proof_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS auth_challenges_enrollment_idx
    ON checklist.auth_challenges (enrollment_id, enrollment_purpose)
    WHERE enrollment_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS auth_challenges_issuer_id_idx
    ON checklist.auth_challenges (issuer_id)
    WHERE issuer_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS auth_challenges_unused_expiry_idx
    ON checklist.auth_challenges (expires_at)
    WHERE used_at IS NULL;

-- F7 / F6: `objects` and `attachments` FK children, plus `object_removal_intents(object_id)`
-- probed by `fence_retention_reference()` for admitted or dispatched removals.
CREATE INDEX IF NOT EXISTS storage_holds_object_id_idx
    ON checklist.storage_holds (object_id)
    WHERE object_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS storage_holds_attachment_id_idx
    ON checklist.storage_holds (project_id, attachment_id)
    WHERE attachment_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS transfer_grants_object_id_idx
    ON checklist.transfer_grants (object_id);

CREATE INDEX IF NOT EXISTS object_removal_intents_object_id_idx
    ON checklist.object_removal_intents (object_id);

CREATE INDEX IF NOT EXISTS uploads_object_id_idx
    ON checklist.uploads (object_id);

CREATE INDEX IF NOT EXISTS uploads_previous_object_id_idx
    ON checklist.uploads (previous_object_id)
    WHERE previous_object_id IS NOT NULL;

-- F7: remaining `payloads` FK children so `discard_unowned` anti-joins use partial indexes.
CREATE INDEX IF NOT EXISTS workflow_records_payload_id_idx
    ON checklist.workflow_records (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS internal_receipts_payload_id_idx
    ON checklist.internal_receipts (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS manifests_payload_id_idx
    ON checklist.manifests (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS media_records_payload_id_idx
    ON checklist.media_records (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS project_revisions_payload_id_idx
    ON checklist.project_revisions (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS cleanup_previews_payload_id_idx
    ON checklist.cleanup_previews (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS import_records_payload_id_idx
    ON checklist.import_records (payload_id)
    WHERE payload_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS query_snapshots_payload_id_idx
    ON checklist.query_snapshots (payload_id)
    WHERE payload_id IS NOT NULL;

-- F6: refine `fence_retention_reference()` to skip the `object_references` UNION
-- entirely for direct object references/holds while preserving deterministic
-- `ORDER BY o.id FOR SHARE` locking via `objects_pkey` and indexed removal checks
-- via `object_removal_intents_object_id_idx`.
CREATE OR REPLACE FUNCTION fence_retention_reference() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    held_attachment entity_id;
    held_project entity_id;
    covered uuid[];
    target record;
BEGIN
    IF TG_TABLE_NAME <> 'object_references' THEN
        IF NEW.state <> 'active' THEN RETURN NEW; END IF;
        held_attachment := NEW.attachment_id;
        held_project := NEW.project_id;
    ELSIF NOT NEW.active THEN
        RETURN NEW;
    END IF;
    IF held_attachment IS NULL THEN
        IF NEW.object_id IS NULL THEN RETURN NEW; END IF;
        covered := ARRAY[NEW.object_id];
    ELSE
        covered := ARRAY(
            SELECT NEW.object_id WHERE NEW.object_id IS NOT NULL
            UNION
            SELECT r.object_id FROM object_references r
            WHERE r.project_id = held_project
              AND r.ref_kind = 'attachment' AND r.ref_id = held_attachment AND r.active);
    END IF;
    FOR target IN SELECT o.id, o.state FROM objects o WHERE o.id = ANY(covered) ORDER BY o.id FOR SHARE LOOP
        IF target.state IN ('trash_pending','expired')
           OR (TG_TABLE_NAME = 'object_references' AND target.state = 'trashed')
           OR EXISTS (SELECT FROM object_removal_intents i WHERE i.object_id = target.id
                        AND (i.state = 'admitted' OR i.release_dispatched_at IS NOT NULL)) THEN
            RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'object removal already admitted';
        END IF;
    END LOOP;
    RETURN NEW;
END
$$;
