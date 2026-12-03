SET LOCAL search_path TO checklist, pg_catalog;

-- Zero daily days is an explicit owner Settings selection. Text answers
-- still require at least one day.
ALTER TABLE backup_retention_confirmations
    DROP CONSTRAINT backup_retention_confirmations_daily_days_check,
    ADD CHECK (daily_days BETWEEN (CASE WHEN source = 'owner_settings' THEN 0 ELSE 1 END) AND 366);
CREATE INDEX backup_retention_current_idx
    ON backup_retention_confirmations(incarnation,confirmed_at DESC,id DESC);

ALTER TABLE backup_generations
    ADD COLUMN upgrade_protection text CHECK (upgrade_protection IN ('current','prepared','historical')),
    ADD COLUMN receipt_principal entity_id,
    ADD COLUMN receipt_command_id entity_id,
    ADD FOREIGN KEY (receipt_principal,receipt_command_id) REFERENCES commands MATCH FULL
        DEFERRABLE INITIALLY DEFERRED,
    ADD UNIQUE (receipt_principal,receipt_command_id),
    ADD COLUMN retirement small_json,
    ADD CHECK (retirement IS NULL OR state IN ('retiring','retired'));

CREATE INDEX restore_backup_holds_idx
    ON storage_holds(owner_reference_id)
    WHERE kind='restore_backup' AND state='active';
CREATE INDEX backup_retention_scan_idx
    ON backup_generations(created_at DESC,id COLLATE "C")
    WHERE state NOT IN ('retiring','retired');

-- A lost restore worker is reconciled by its original operation ID. A
-- signed retry can read that operation and must never start another worker.
UPDATE operations SET recoverable=false,revision=revision+1
    WHERE recoverable AND method IN ('restore_preview','restore_create');
ALTER TABLE operations ALTER COLUMN first_terminal SET EXPRESSION AS
    (method IN ('backup_create','media_round_delete','restore_preview','restore_create'));

CREATE FUNCTION lock_backup_records() RETURNS void LANGUAGE plpgsql
SET search_path = checklist, pg_catalog AS $$
BEGIN
    PERFORM singleton FROM epic_reference_fence WHERE singleton FOR SHARE;
    PERFORM pg_advisory_xact_lock(0x434c4241434b5550);
END
$$;

-- Shared admission discards preparation writes when it queues a command.
-- Record the hold on insertion of the operation, before its job can commit.
CREATE FUNCTION protect_queued_restore_source() RETURNS trigger LANGUAGE plpgsql
SET search_path = checklist, pg_catalog AS $$
BEGIN
    PERFORM lock_backup_records();
    INSERT INTO storage_holds(id,object_id,revision,owner_reference_id,kind,state)
    SELECT 'restore:' || NEW.id::text,m.id,1,g.id,'restore_backup','active'
    FROM backup_generations g
    JOIN objects m ON m.id=g.manifest_object AND m.bucket_role='operator_recovery'
         AND m.state='available' AND m.sha256=g.manifest_sha256
    JOIN owner_proofs p ON p.challenge_id=(NEW.intent->>'owner_proof_id')::uuid
         AND p.command_id::text=NEW.command_id AND p.principal=NEW.principal
         AND p.action=NEW.method AND p.incarnation=NEW.incarnation AND p.payload_digest=NEW.intent_digest
    WHERE g.id=NEW.intent#>>'{args,backup_id}' AND g.state='complete' AND g.verified_at IS NOT NULL
      AND (NEW.method='restore_preview' OR encode(g.manifest_sha256,'hex')=NEW.intent#>>'{args,manifest_sha256}')
    FOR SHARE OF g,m;
    IF NOT FOUND THEN
        -- A change between the preflight savepoint and operation insertion
        -- must re-run signed admission and project the ordinary refusal.
        RAISE EXCEPTION 'managed restore source changed during admission' USING ERRCODE='40001';
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER protect_queued_restore_source AFTER INSERT ON operations FOR EACH ROW
    WHEN (NEW.state='queued' AND NEW.method IN ('restore_preview','restore_create')
          AND NEW.intent->>'owner_proof_id' IS NOT NULL AND NEW.intent#>>'{args,backup_id}' IS NOT NULL)
    EXECUTE FUNCTION protect_queued_restore_source();

-- Isolated import supplies the incarnation established by the verified capture.
-- Change projections only. The canonical receipt, its expiry and private
-- first-error binding are never rewritten.
CREATE FUNCTION reconcile_captured_backup_operations(verified_source uuid)
RETURNS bigint LANGUAGE sql
SET search_path = checklist, pg_catalog AS $$
    WITH repaired AS (
        UPDATE operations o SET state='succeeded', revision=o.revision+1,
            outcome_unknown=false, recoverable=false, interruption_code=NULL,
            interruption_replay_until=NULL, terminal_at=COALESCE(o.terminal_at,clock_timestamp())
        FROM operation_semantic_commits_for(verified_source) proof
        WHERE o.id=proof.operation_id AND o.method='backup_create'
            AND o.state IN ('queued','running','failed')
        RETURNING o.id
    ), suspended AS (
        UPDATE worker_jobs j SET state='suspended', lease_owner=NULL,
            lease_until=NULL, last_error_code='OPERATION_RESTORED'
        FROM repaired r WHERE j.kind='operation' AND j.target_id=r.id::text
            AND j.state IN ('ready','leased')
    )
    SELECT count(*) FROM repaired;
$$;

-- A ticket purge can remove the source answer body. Keep the confirmed rule,
-- original IDs, answer time and signed proof without anchoring the body.
ALTER TABLE backup_retention_confirmations
    ADD COLUMN live_response_id entity_id,
    ADD COLUMN answered_at timestamptz;
UPDATE backup_retention_confirmations c
SET live_response_id=c.response_id,answered_at=r.created_at
FROM request_responses r
WHERE (r.project_id,r.request_id,r.id,r.proof_id)=(c.project_id,c.request_id,c.response_id,c.proof_id);
DO $$
DECLARE
    old_link text;
BEGIN
    SELECT conname INTO STRICT old_link FROM pg_constraint
    WHERE conrelid='backup_retention_confirmations'::regclass AND confrelid='request_responses'::regclass;
    EXECUTE format('ALTER TABLE backup_retention_confirmations DROP CONSTRAINT %I', old_link);
END
$$;
ALTER TABLE backup_retention_confirmations
    ADD FOREIGN KEY (project_id,request_id,live_response_id,proof_id)
        REFERENCES request_responses(project_id,request_id,id,proof_id)
        ON DELETE SET NULL (live_response_id),
    ADD CHECK (live_response_id IS NULL OR live_response_id=response_id),
    ADD CHECK ((source='owner_answer')=(answered_at IS NOT NULL));

CREATE INDEX automatic_backup_retention_history_idx ON events(seq DESC)
    WHERE kind IN ('backup_pruned','backup_retention_deferred') AND project_id IS NULL
      AND payload->>'origin'='automatic_backup_retention';
