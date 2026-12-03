-- The internal 3I report writer uses the existing 4A copy fence with the reviewer role.
CREATE OR REPLACE FUNCTION checklist.fence_object_copy() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    target record;
BEGIN
    SELECT o.project_id, o.ticket_id, o.object_series_id, i.kind INTO STRICT target
    FROM checklist.objects o JOIN checklist.issuer_bindings i ON i.id = NEW.issuer_id
    WHERE o.id = NEW.object_id;
    PERFORM 1 FROM checklist.object_authority(
        NEW.issuer_id, target.project_id, target.kind = 'owner_device',
        CASE WHEN NEW.capability = 'review_evidence_add' THEN 'reviewer' ELSE 'worker' END,
        NEW.capability, true
    ) a
    WHERE a.principal = NEW.principal AND a.issuer_generation = NEW.issuer_generation
      AND a.grant_generation = NEW.grant_generation AND a.epoch = NEW.authority_epoch
      AND a.incarnation = NEW.incarnation;
    IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'object copy authority changed'; END IF;
    PERFORM checklist.enforce_object_copy_target(
        target.project_id, target.ticket_id, target.object_series_id,
        NEW.ticket_revision, NEW.previous_object_id
    );
    RETURN NEW;
END
$$;

CREATE INDEX assembly_media_deletion_head ON checklist.operations(project_id,created_at,id)
WHERE method='media_round_delete' AND state IN ('queued','running');

CREATE INDEX assembly_media_import_wait ON checklist.internal_receipts(project_id,(details->>'import_id'))
WHERE family='media_delete_wait' AND state='waiting';

CREATE FUNCTION checklist.wake_media_deletion_after_import() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
BEGIN
    IF OLD.kind='attachment_import' AND OLD.state IN ('committed','repair_required')
       AND NEW.state NOT IN ('committed','repair_required') THEN
        WITH matched AS (
            DELETE FROM internal_receipts r WHERE r.project_id=NEW.project_id
              AND r.family='media_delete_wait' AND r.state='waiting' AND r.details->>'import_id'=NEW.id
            RETURNING r.project_id,r.subject_id
        ) UPDATE worker_jobs w SET available_at=clock_timestamp(),last_error_code=NULL
           FROM matched m WHERE w.project_id=m.project_id AND w.target_id=m.subject_id
             AND w.kind='operation' AND w.state='ready' AND w.last_error_code='media_import_recovery';
        IF FOUND THEN PERFORM pg_notify('checklist_jobs',''); END IF;
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER assembly_media_import_complete AFTER UPDATE OF state ON checklist.storage_jobs
FOR EACH ROW WHEN (OLD.state IS DISTINCT FROM NEW.state)
EXECUTE FUNCTION checklist.wake_media_deletion_after_import();

CREATE FUNCTION checklist.wake_media_deletion_after_head() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
BEGIN
    DELETE FROM internal_receipts WHERE project_id=NEW.project_id AND family='media_delete_wait'
        AND subject_id=NEW.id::text;
    PERFORM pg_notify('checklist_jobs','');
    RETURN NEW;
END
$$;

CREATE TRIGGER assembly_media_head_complete AFTER UPDATE OF state ON checklist.operations
FOR EACH ROW WHEN (OLD.method='media_round_delete' AND OLD.state IN ('queued','running')
    AND NEW.state NOT IN ('queued','running')) EXECUTE FUNCTION checklist.wake_media_deletion_after_head();
