SET LOCAL search_path TO checklist, pg_catalog;

-- A single frozen document replaces the unused per-version schedule staging
-- table. Result rows live in the existing storage receipt journal.
ALTER TABLE clear_schedules
    ADD COLUMN manifest jsonb NOT NULL DEFAULT '[]',
    ADD COLUMN manifest_digest sha256_digest,
    ADD COLUMN applied_job_id entity_id UNIQUE REFERENCES storage_jobs,
    ADD CONSTRAINT clear_schedule_manifest_count CHECK (
        jsonb_typeof(manifest) = 'array' AND jsonb_array_length(manifest) = item_count
    ) NOT VALID;
CREATE INDEX clear_schedule_expiry ON clear_schedules(expires_at,id)
    WHERE applied_job_id IS NULL;

CREATE FUNCTION protect_clear_schedule() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        IF OLD.applied_job_id IS NOT NULL AND EXISTS (
            SELECT FROM storage_jobs WHERE id=OLD.applied_job_id AND state <> 'complete'
        ) THEN
            RAISE EXCEPTION USING ERRCODE='23514', MESSAGE='clear schedule is pinned';
        END IF;
        RETURN OLD;
    END IF;
    IF (to_jsonb(OLD)-'applied_job_id') <> (to_jsonb(NEW)-'applied_job_id')
        OR OLD.applied_job_id IS NOT NULL THEN
        RAISE EXCEPTION USING ERRCODE='23514', MESSAGE='clear schedule is immutable';
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER clear_schedule_immutable BEFORE UPDATE OR DELETE ON clear_schedules
FOR EACH ROW EXECUTE FUNCTION protect_clear_schedule();

ALTER TABLE object_removal_intents
    ADD COLUMN cleanup_worker_id uuid REFERENCES worker_jobs,
    ADD COLUMN backup_id entity_id,
    ADD COLUMN release_dispatched_at timestamptz,
    ADD COLUMN release_verified_at timestamptz,
    ADD COLUMN released_at timestamptz;
CREATE INDEX object_removals_admitted_idx ON object_removal_intents(id) WHERE state='admitted';
CREATE INDEX object_abandoned_due_idx ON object_removal_intents(finished_at,id)
    WHERE state='abandoned' AND released_at IS NULL AND cleanup_worker_id IS NOT NULL;
CREATE INDEX object_trash_due_idx ON objects(trash_expires_at,id) WHERE state='trashed';

-- Independent captures and cleanup take this fence after the shared reference
-- corpus and before the backup-record fence. The coarse barrier is durable.
CREATE FUNCTION lock_object_retention() RETURNS void
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
BEGIN
    PERFORM 1 FROM epic_reference_fence WHERE singleton FOR UPDATE;
    PERFORM pg_advisory_xact_lock(4849322660381414402);
    PERFORM checklist.lock_backup_records();
END
$$;

-- Fence every publisher, including writers outside 4A and 4B. An ordinary
-- hold may cover protected Trash. No new live reference may cover it.
CREATE FUNCTION fence_retention_reference() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    target record;
    attachment text;
    project text;
BEGIN
    IF TG_TABLE_NAME = 'object_references' THEN
        IF NOT NEW.active THEN RETURN NEW; END IF;
    ELSE
        IF NEW.state <> 'active' THEN RETURN NEW; END IF;
        attachment:=NEW.attachment_id;
        project:=NEW.project_id;
    END IF;
    FOR target IN
        SELECT o.id,o.state FROM objects o
        WHERE o.id = NEW.object_id OR (attachment IS NOT NULL AND EXISTS (
            SELECT FROM object_references r WHERE r.object_id=o.id
              AND r.active AND r.ref_kind='attachment' AND r.project_id=project AND r.ref_id=attachment
        ))
        ORDER BY o.id FOR SHARE
    LOOP
        IF target.state IN ('trash_pending','expired') OR
            (TG_TABLE_NAME = 'object_references' AND target.state = 'trashed') OR EXISTS (
                SELECT FROM object_removal_intents i WHERE i.object_id=target.id
                    AND (i.state='admitted' OR i.release_dispatched_at IS NOT NULL)
            ) THEN
            RAISE EXCEPTION USING ERRCODE='55000', MESSAGE='object removal already admitted';
        END IF;
    END LOOP;
    RETURN NEW;
END
$$;
CREATE TRIGGER retention_reference_fence BEFORE INSERT OR UPDATE OF object_id,active ON object_references
FOR EACH ROW EXECUTE FUNCTION fence_retention_reference();
CREATE TRIGGER retention_hold_fence BEFORE INSERT OR UPDATE OF object_id,attachment_id,project_id,state,expires_at ON storage_holds
FOR EACH ROW EXECUTE FUNCTION fence_retention_reference();

CREATE FUNCTION retention_due_for_new_object() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
BEGIN
    IF NEW.bucket_role='managed' AND NEW.ticket_id IS NOT NULL THEN
        SELECT t.closed_at + p.closed_days * interval '24 hours' INTO NEW.retain_until
        FROM tickets t JOIN projects p ON p.id=t.project_id
        WHERE (t.project_id,t.id)=(NEW.project_id,NEW.ticket_id);
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER retention_new_object_due BEFORE INSERT ON objects
FOR EACH ROW EXECUTE FUNCTION retention_due_for_new_object();

CREATE FUNCTION retention_ticket_dates() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
BEGIN
    UPDATE objects o SET retain_until=NEW.closed_at + p.closed_days * interval '24 hours'
    FROM projects p WHERE (o.project_id,o.ticket_id)=(NEW.project_id,NEW.id)
      AND p.id=NEW.project_id AND o.bucket_role='managed'
      AND o.state IN ('reserved','uploaded','verifying','available')
      AND o.retain_until IS DISTINCT FROM NEW.closed_at + p.closed_days * interval '24 hours';
    RETURN NEW;
END
$$;
CREATE TRIGGER retention_ticket_due AFTER UPDATE OF closed_at ON tickets
FOR EACH ROW WHEN (OLD.closed_at IS DISTINCT FROM NEW.closed_at)
EXECUTE FUNCTION retention_ticket_dates();

CREATE FUNCTION retention_policy_dates() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
BEGIN
    UPDATE objects o SET retain_until=t.closed_at + NEW.closed_days * interval '24 hours'
    FROM tickets t WHERE (o.project_id,o.ticket_id)=(t.project_id,t.id)
      AND t.project_id=NEW.id AND t.closed_at IS NOT NULL AND o.bucket_role='managed'
      AND o.state IN ('reserved','uploaded','verifying','available')
      AND o.retain_until IS DISTINCT FROM t.closed_at + NEW.closed_days * interval '24 hours';
    RETURN NEW;
END
$$;
CREATE TRIGGER retention_policy_due AFTER UPDATE OF closed_days ON projects
FOR EACH ROW WHEN (OLD.closed_days IS DISTINCT FROM NEW.closed_days)
EXECUTE FUNCTION retention_policy_dates();

UPDATE objects o SET retain_until=t.closed_at + p.closed_days * interval '24 hours'
FROM tickets t JOIN projects p ON p.id=t.project_id
WHERE (o.project_id,o.ticket_id)=(t.project_id,t.id) AND o.bucket_role='managed'
  AND o.state IN ('reserved','uploaded','verifying','available')
  AND o.retain_until IS DISTINCT FROM t.closed_at + p.closed_days * interval '24 hours';

CREATE FUNCTION clear_object_reason(target objects, at_time timestamptz) RETURNS text
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT CASE
      WHEN target.state='trash_pending' THEN 'removal_in_flight'
      WHEN target.state='trashed' THEN 'protected_trash'
      WHEN target.state<>'available' THEN 'unavailable'
      WHEN EXISTS (
          SELECT FROM tickets t
          WHERE (t.project_id,t.id)=(target.project_id,target.ticket_id)
            AND (t.active_attempt_id IS NOT NULL OR t.details->>'active_verification_request_id' IS NOT NULL)
      ) OR EXISTS (
          SELECT FROM attempts a WHERE (a.project_id,a.task_id)=(target.project_id,target.ticket_id)
            AND a.state='active'
      ) OR EXISTS (
          SELECT FROM review_requests r WHERE (r.project_id,r.task_id)=(target.project_id,target.ticket_id)
            AND r.state NOT IN ('pass','reject','passed','rejected','closed','canceled','cancelled',
                'superseded','resolved','waived','returned','evidence_missing','not_run','blocked')
      ) OR EXISTS (
          SELECT FROM workflow_records w WHERE (w.project_id=target.project_id OR w.project_id IS NULL)
            AND w.family='source_execution' AND COALESCE(w.task_id,w.details->>'task_id')=target.ticket_id
            AND (COALESCE(w.state,w.details->>'state') IN ('queued','running','interrupted','unknown')
                 OR w.details->'process_stop_unverified'='true'::jsonb)
      ) OR EXISTS (
          SELECT FROM human_requests h WHERE (h.project_id,h.task_id)=(target.project_id,target.ticket_id)
            AND h.state NOT IN ('answered','canceled','cancelled','superseded','resolved')
      ) THEN 'ticket_work_pending'
      WHEN target.hold OR EXISTS (
          SELECT FROM storage_holds h
          WHERE h.state='active' AND (h.expires_at IS NULL OR h.expires_at>at_time)
            AND (h.object_id=target.id OR EXISTS (
                SELECT FROM object_references r WHERE r.object_id=target.id AND r.active
                  AND r.ref_kind='attachment' AND (r.project_id,r.ref_id)=(h.project_id,h.attachment_id)
            ))
      ) THEN 'active_hold'
      WHEN EXISTS (
          SELECT FROM transfer_grants g WHERE g.object_id=target.id AND g.method='GET'
            AND (g.expires_at>at_time OR EXISTS (SELECT FROM transfer_admissions a WHERE a.grant_id=g.id
                                            AND a.finished_at IS NULL AND a.deadline>at_time))
      ) THEN 'active_reader'
      WHEN EXISTS (
          SELECT FROM object_references r WHERE r.object_id=target.id AND r.active
            AND NOT (r.ref_kind='object_series' AND r.representation='current'
                     AND r.ref_id=target.object_series_id::text
                     AND r.project_id IS NOT DISTINCT FROM target.project_id
                     AND r.ticket_id IS NOT DISTINCT FROM target.ticket_id)
      ) THEN 'active_reference'
      WHEN NOT EXISTS (SELECT FROM epic_reference_fence WHERE singleton AND index_ready)
           OR EXISTS (SELECT FROM epic_unproven_sources) THEN 'reference_unproved'
      WHEN EXISTS (
          SELECT FROM epic_incoming_refs e WHERE e.source_kind='record'
            AND e.target IN (target.id::text,target.object_key)
            AND e.source_id<>checklist.epic_reference_source_id('objects','record',jsonb_build_object('id',target.id))
            AND NOT EXISTS (
                SELECT FROM storage_holds h WHERE h.object_id=target.id
                  AND e.source_id=checklist.epic_reference_source_id('storage_holds','record',to_jsonb(h))
            )
            AND NOT EXISTS (
                SELECT FROM object_references r WHERE r.object_id=target.id
                  AND ((r.ref_kind='object_series' AND r.representation='current'
                        AND r.ref_id=target.object_series_id::text
                        AND r.project_id IS NOT DISTINCT FROM target.project_id
                        AND r.ticket_id IS NOT DISTINCT FROM target.ticket_id) OR NOT r.active)
                  AND e.source_id=checklist.epic_reference_source_id('object_references','record',to_jsonb(r))
            )
      ) THEN 'retained_reference'
      WHEN target.retain_until>at_time THEN 'not_due'
      WHEN NOT EXISTS (
          SELECT FROM backup_objects b JOIN cleanup_backup_generations g ON g.id=b.backup_id
          JOIN backup_generations generation ON generation.id=g.id
          JOIN objects m ON m.id=generation.manifest_object
          WHERE b.object_id=target.id AND (b.size,b.sha256)=(target.size,target.sha256)
            AND b.provider_version IS NULL AND m.bucket_role='operator_recovery'
            AND m.state='available' AND m.sha256=generation.manifest_sha256
      ) THEN 'backup_required'
      ELSE NULL
    END
$$;

-- pg_dump bytes and the sealed recovery manifest are private. Captured source
-- identities remain after publication for verification and R8 retirement.
ALTER TABLE backup_capture_barriers
    ADD COLUMN database_part uuid REFERENCES objects,
    ADD COLUMN manifest_part uuid REFERENCES objects,
    ADD COLUMN capture_metadata jsonb;
ALTER TABLE backup_capture_locators
    ADD COLUMN dispatch_at timestamptz;
ALTER TABLE portable_exports ADD COLUMN revoked_at timestamptz;
ALTER TABLE backup_capture_barriers
    ADD COLUMN database_dispatch_at timestamptz,
    ADD COLUMN manifest_dispatch_at timestamptz;
CREATE UNIQUE INDEX backup_single_active_capture ON backup_capture_barriers((true))
    WHERE state IN ('draining','capturing');
ALTER TABLE portable_exports
    ADD COLUMN project_id entity_id REFERENCES projects,
    ADD COLUMN issuer_id entity_id REFERENCES issuer_bindings,
    ADD COLUMN issuer_generation revision_number,
    ADD COLUMN grant_generation revision_number,
    ADD CONSTRAINT portable_scope_binding CHECK (
        num_nonnulls(project_id,issuer_id,issuer_generation,grant_generation) IN (0,4)
    );

CREATE FUNCTION invalidate_portable_scope() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
BEGIN
    WITH changed AS (
        UPDATE portable_exports e SET revoked_at=clock_timestamp()
        WHERE e.project_id=OLD.project_id AND e.issuer_id=OLD.issuer_id
          AND e.grant_generation=OLD.generation AND e.revoked_at IS NULL
        RETURNING manifest_object
    )
    UPDATE objects o SET state='expired',updated_at=clock_timestamp()
    FROM changed WHERE o.id=changed.manifest_object;
    RETURN NULL;
END
$$;
CREATE TRIGGER portable_scope_revoked AFTER UPDATE OF generation,revoked_at ON project_grants
FOR EACH ROW WHEN ((OLD.generation,OLD.revoked_at) IS DISTINCT FROM (NEW.generation,NEW.revoked_at))
EXECUTE FUNCTION invalidate_portable_scope();
CREATE TRIGGER portable_scope_removed AFTER DELETE ON project_grants
FOR EACH ROW EXECUTE FUNCTION invalidate_portable_scope();

ALTER TABLE transfer_grants
    ADD COLUMN portable_manifest_digest sha256_digest,
    ADD COLUMN portable_object_sha256 sha256_digest,
    ADD COLUMN portable_object_version revision_number,
    ADD CONSTRAINT portable_grant_proof CHECK (
        num_nonnulls(portable_manifest_digest,portable_object_sha256,portable_object_version)=0
        OR (portable_export_id IS NOT NULL
            AND num_nonnulls(portable_manifest_digest,portable_object_sha256,portable_object_version)=3)
    );

-- Call after locking the issuer and before locking transfer or object rows.
-- Keep these locks through edge admission or the bounded handoff.
CREATE FUNCTION lock_portable_transfer(grant_id uuid, current_incarnation uuid,
                                      current_principal text, current_epoch bigint) RETURNS boolean
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    bound_project text;
    bound_issuer text;
    bound_generation bigint;
BEGIN
    SELECT e.project_id,e.issuer_id,e.grant_generation
      INTO bound_project,bound_issuer,bound_generation
      FROM transfer_grants g JOIN portable_exports e ON e.id=g.portable_export_id
     WHERE g.id=grant_id;
    IF NOT FOUND THEN RETURN false; END IF;
    PERFORM 1 FROM project_grants p
     WHERE p.project_id=bound_project AND p.issuer_id=bound_issuer AND p.generation=bound_generation
       AND p.revoked_at IS NULL AND p.workspace_id IS NULL
     FOR SHARE;
    IF NOT FOUND THEN RETURN false; END IF;

    PERFORM 1 FROM transfer_grants g
      JOIN portable_exports e ON e.id=g.portable_export_id
      JOIN objects m ON m.id=e.manifest_object
      JOIN portable_export_items i ON (i.export_id,i.object_id)=(e.id,g.object_id)
      JOIN objects o ON o.id=i.object_id
     WHERE g.id=grant_id AND g.method='GET' AND g.generation=current_epoch
       AND g.range_from IS NULL AND g.range_to IS NULL
       AND e.project_id=bound_project AND e.issuer_id=bound_issuer AND e.grant_generation=bound_generation
       AND e.issuer_id=g.issuer_id AND e.issuer_generation=g.issuer_generation
       AND e.incarnation=current_incarnation AND e.principal=current_principal
       AND e.scope_digest=g.source_scope AND e.revoked_at IS NULL
       AND m.state='available' AND m.provider_version IS NULL AND m.kind='export'
       AND m.bucket_role='portable_export' AND m.bucket=o.bucket
       AND m.object_key='portable/'||e.id::text||'/'||m.id::text
       AND m.sha256=e.manifest_digest AND m.sha256=g.portable_manifest_digest
       AND o.kind='export' AND o.bucket_role='portable_export' AND o.state='available'
       AND o.provider_version IS NULL AND o.object_version=g.portable_object_version
       AND o.bucket=g.locator#>>'{locator,bucket}' AND o.object_key=g.locator#>>'{locator,key}'
       AND o.object_key='portable/'||e.id::text||'/'||o.id::text
       AND o.size=g.expected_bytes AND o.sha256=g.portable_object_sha256
     FOR SHARE OF g,e,m,i,o;
    RETURN FOUND;
END
$$;
