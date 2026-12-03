-- Existing rows lack a 4A authorizing binding and cannot use its lifecycle.
ALTER TABLE checklist.uploads
    ADD COLUMN issuer_id checklist.entity_id REFERENCES checklist.issuer_bindings,
    ADD COLUMN issuer_generation checklist.revision_number,
    ADD COLUMN authority_epoch checklist.revision_number,
    ADD COLUMN incarnation uuid,
    ADD COLUMN capability text,
    ADD COLUMN previous_object_id uuid REFERENCES checklist.objects,
    ADD COLUMN ticket_revision checklist.revision_number,
    ADD COLUMN commit_command_id uuid,
    ADD CONSTRAINT uploads_bound_authority CHECK (
        num_nonnulls(issuer_id, issuer_generation, authority_epoch, incarnation, capability)
        IN (0, 5)),
    ADD CONSTRAINT uploads_bound_state CHECK (
        issuer_id IS NULL OR state IN ('reserved','copying','copy_dispatched','published','quarantined','expired'));
CREATE UNIQUE INDEX active_object_series_head
    ON checklist.object_references(ref_id)
    WHERE ref_kind='object_series' AND representation='current' AND active;

CREATE UNIQUE INDEX uploads_bound_object_unique ON checklist.uploads(object_id) WHERE issuer_id IS NOT NULL;

-- Hold the same live identity, broker and project rows that protect transfer
-- handoffs. Keep these locks until the metadata or dispatch transition commits.
CREATE FUNCTION checklist.object_authority(
    issuer text, project text, owner boolean, required_role text, action text, needs_write boolean
) RETURNS TABLE(principal text, issuer_generation bigint, grant_generation bigint, epoch bigint, incarnation uuid)
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    workspace text;
BEGIN
    IF NOT pg_try_advisory_xact_lock_shared(4849322660381414401) THEN
        RETURN;
    END IF;
    SELECT i.authority_epoch, i.incarnation INTO epoch, incarnation
    FROM checklist.installation i
    WHERE i.singleton AND i.admission_mode = 'writable' AND NOT pg_is_in_recovery()
      AND NOT EXISTS (SELECT 1 FROM checklist.promotion_boundary WHERE promoted_at IS NULL);
    IF NOT FOUND THEN RETURN; END IF;

    SELECT i.principal, i.generation INTO principal, issuer_generation
    FROM checklist.issuer_bindings i
    WHERE i.id = issuer AND i.revoked_at IS NULL
      AND i.kind = CASE WHEN owner THEN 'owner_device' ELSE 'agent_session' END
    FOR SHARE;
    IF NOT FOUND THEN RETURN; END IF;

    SELECT g.generation, g.workspace_id INTO grant_generation, workspace
    FROM checklist.project_grants g
    WHERE g.issuer_id = issuer AND g.project_id = project AND g.revoked_at IS NULL
    FOR SHARE;
    IF NOT FOUND THEN RETURN; END IF;

    IF owner THEN
        IF workspace IS NULL THEN RETURN NEXT; END IF;
        RETURN;
    END IF;

    PERFORM 1 FROM checklist.sessions s
    JOIN checklist.identity_broker_sessions b ON b.session_id = s.id
    JOIN checklist.workspace_grants w ON w.id = b.workspace_id AND w.machine_id = s.machine_id
    JOIN checklist.issuer_bindings m ON m.id = w.machine_id
    JOIN checklist.identity_machines im ON im.issuer_id = m.id
    JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id = w.id
    JOIN checklist.project_grants mg ON mg.project_id = w.project_id AND mg.issuer_id = m.id
    JOIN checklist.project_grants ag ON ag.project_id = w.project_id AND ag.issuer_id = s.id
    WHERE s.id = issuer AND s.authorization_generation = issuer_generation
      AND s.state = 'active' AND s.ended_at IS NULL
      AND w.project_id = project AND w.id = workspace AND w.revision = b.workspace_revision AND w.revoked_at IS NULL
      AND b.attestation->>'workspace_id' = w.id AND b.attestation->>'root_ref' = w.root_ref
      AND b.attestation->>'root_fingerprint' = encode(w.root_fingerprint, 'hex')
      AND b.attestation->>'binding_scope' = w.binding_scope
      AND im.providers ? (b.attestation->>'provider')
      AND m.kind = 'machine' AND m.revoked_at IS NULL AND m.generation = b.machine_generation
      AND mg.generation = b.machine_grant_generation AND mg.revoked_at IS NULL
      AND (mg.workspace_id IS NULL OR mg.workspace_id = w.id)
      AND (NOT needs_write OR w.permission = 'write')
      AND (b.attestation->'roles') ? required_role AND (b.attestation->'capabilities') ? action
      AND ag.capabilities ? action AND mg.capabilities ? action AND wc.capabilities ? action
    FOR SHARE OF s,b,w,m,im,wc,mg,ag;
    IF FOUND THEN RETURN NEXT; END IF;
END
$$;

CREATE FUNCTION checklist.enforce_object_copy_target(
    target_project_id checklist.entity_id, target_ticket_id checklist.entity_id,
    target_series_id uuid, target_ticket_revision checklist.revision_number, previous_object_id uuid
) RETURNS void
LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, checklist AS $$
DECLARE
    current_head uuid;
BEGIN
    IF pg_trigger_depth() = 0 THEN
        RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'object copy target requires a trigger';
    END IF;
    IF target_ticket_id IS NOT NULL THEN
        -- The adapter already locks the object. NOWAIT avoids waiting on a
        -- ticket writer that follows the ticket-before-object order.
        PERFORM 1 FROM checklist.tickets
        WHERE project_id = target_project_id AND id = target_ticket_id
          AND revision = target_ticket_revision AND NOT purged AND NOT trashed
        FOR SHARE NOWAIT;
        IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'object copy target changed'; END IF;
    END IF;
    -- The adapter's object write lock precedes this trigger. Try the series
    -- lock without waiting to avoid a cycle with a normal publisher.
    IF NOT pg_try_advisory_xact_lock(hashtextextended(target_series_id::text, 43404)) THEN
        RAISE EXCEPTION USING ERRCODE = '55P03', MESSAGE = 'object series is busy';
    END IF;
    SELECT r.object_id INTO current_head FROM checklist.object_references r
    WHERE r.ref_kind = 'object_series' AND r.ref_id = target_series_id::text
      AND r.representation = 'current' AND r.active;
    IF current_head IS DISTINCT FROM previous_object_id THEN
        RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'object series changed';
    END IF;
    IF current_head IS NOT NULL THEN
        PERFORM 1 FROM checklist.objects WHERE id = current_head AND state = 'available' FOR SHARE NOWAIT;
        IF NOT FOUND OR EXISTS (SELECT FROM checklist.object_removal_intents WHERE object_id = current_head
                                AND state = 'admitted') THEN
            RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'object series head is unavailable';
        END IF;
    END IF;
    UPDATE checklist.promotion_boundary SET external_effect_admitted = true
    WHERE promoted_at IS NOT NULL AND NOT external_effect_admitted;
END
$$;

-- Maintenance::finalize claims the one-shot dispatch in its own transaction.
-- Qualify that exact transition before Garage can receive a copy, even if
-- authority changed while the staged file was being verified.
CREATE FUNCTION checklist.fence_object_copy() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    target record;
BEGIN
    SELECT o.project_id, o.ticket_id, o.object_series_id, i.kind INTO STRICT target
    FROM checklist.objects o JOIN checklist.issuer_bindings i ON i.id = NEW.issuer_id
    WHERE o.id = NEW.object_id;
    PERFORM 1 FROM checklist.object_authority(
        NEW.issuer_id, target.project_id, target.kind = 'owner_device', 'worker', NEW.capability, true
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
CREATE TRIGGER object_copy_authority BEFORE UPDATE OF state ON checklist.uploads
FOR EACH ROW WHEN (NEW.state = 'copy_dispatched' AND OLD.state = 'copying' AND NEW.issuer_id IS NOT NULL)
EXECUTE FUNCTION checklist.fence_object_copy();
