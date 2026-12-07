CREATE FUNCTION checklist.broker_capability_allows(
    attested jsonb, owner_capabilities jsonb, action text, worker boolean
) RETURNS boolean
LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog, checklist AS $$
    SELECT checklist.capability_allows(
        CASE WHEN worker AND action <> 'codex_handoff_report'
            THEN COALESCE(owner_capabilities, attested)
            ELSE attested
        END,
        action, worker
    )
$$;

CREATE OR REPLACE FUNCTION checklist.object_authority(
    issuer text, project text, owner boolean, required_role text, action text, needs_write boolean
) RETURNS TABLE(principal text, issuer_generation bigint, grant_generation bigint, epoch bigint, incarnation uuid)
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    scoped_workspace text;
    worker boolean := required_role = 'worker';
BEGIN
    IF NOT pg_try_advisory_xact_lock_shared(4849322660381414401) THEN RETURN; END IF;

    SELECT installation.authority_epoch, installation.incarnation INTO epoch, incarnation
    FROM checklist.installation
    WHERE installation.singleton AND installation.admission_mode = 'writable'
      AND NOT pg_is_in_recovery()
      AND NOT EXISTS (SELECT 1 FROM checklist.promotion_boundary WHERE promoted_at IS NULL);
    IF NOT FOUND THEN RETURN; END IF;

    SELECT caller.principal, caller.generation INTO principal, issuer_generation
    FROM checklist.issuer_bindings caller
    WHERE caller.id = issuer AND caller.revoked_at IS NULL
      AND caller.kind = CASE WHEN owner THEN 'owner_device' ELSE 'agent_session' END
    FOR SHARE OF caller;
    IF NOT FOUND THEN RETURN; END IF;

    -- A grant replacement locks the broker binding before the agent grant.
    IF NOT owner THEN
        PERFORM 1 FROM checklist.identity_broker_sessions b
        WHERE b.session_id = issuer FOR SHARE OF b;
        IF NOT FOUND THEN RETURN; END IF;
    END IF;

    SELECT scope.generation, scope.workspace_id INTO grant_generation, scoped_workspace
    FROM checklist.project_grants scope
    WHERE scope.project_id = project AND scope.issuer_id = issuer AND scope.revoked_at IS NULL
    FOR SHARE OF scope;
    IF NOT FOUND THEN RETURN; END IF;

    IF owner THEN
        IF scoped_workspace IS NULL THEN RETURN NEXT; END IF;
        RETURN;
    END IF;

    PERFORM 1
    FROM checklist.identity_broker_sessions b
    JOIN checklist.sessions s ON s.id = b.session_id AND s.machine_id IS NOT NULL
    JOIN checklist.workspace_grants w ON w.id = b.workspace_id AND w.machine_id = s.machine_id
    JOIN checklist.issuer_bindings machine ON machine.id = w.machine_id
    JOIN checklist.identity_machines im ON im.issuer_id = machine.id
    JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id = w.id
    JOIN checklist.project_grants mg ON mg.project_id = w.project_id AND mg.issuer_id = machine.id
    JOIN checklist.project_grants ag ON ag.project_id = w.project_id AND ag.issuer_id = s.id
    WHERE s.id = issuer AND s.authorization_generation = issuer_generation
      AND s.state = 'active' AND s.ended_at IS NULL
      AND w.project_id = project AND w.id = scoped_workspace
      AND w.revision = b.workspace_revision AND w.revoked_at IS NULL
      AND b.attestation->>'workspace_id' = w.id AND b.attestation->>'root_ref' = w.root_ref
      AND b.attestation->>'root_fingerprint' = encode(w.root_fingerprint, 'hex')
      AND b.attestation->>'binding_scope' = w.binding_scope
      AND im.providers ? (b.attestation->>'provider')
      AND machine.kind = 'machine' AND machine.revoked_at IS NULL
      AND machine.generation = b.machine_generation
      AND mg.generation = b.machine_grant_generation AND mg.revoked_at IS NULL
      AND (mg.workspace_id IS NULL OR mg.workspace_id = w.id)
      AND (NOT needs_write OR w.permission = 'write')
      AND (b.attestation->'roles') ? required_role
      AND checklist.broker_capability_allows(b.attestation->'capabilities', b.owner_capabilities, action, worker)
      AND checklist.capability_allows(ag.capabilities, action, worker)
      AND checklist.capability_allows(wc.capabilities, action, worker)
      AND checklist.capability_allows(mg.capabilities, action, true)
    FOR SHARE OF s,b,w,machine,im,wc,mg,ag;
    IF FOUND THEN RETURN NEXT; END IF;
END
$$;
