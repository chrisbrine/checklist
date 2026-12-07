CREATE FUNCTION checklist.capability_allows(capabilities jsonb, action text, expand_full boolean)
RETURNS boolean
LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog, checklist AS $$
    SELECT CASE
        WHEN action IS NULL OR action = 'full' THEN false
        WHEN jsonb_typeof(capabilities) IS DISTINCT FROM 'array' THEN false
        WHEN capabilities ? 'full' THEN expand_full IS TRUE AND capabilities = '["full"]'::jsonb
        ELSE capabilities ? action
    END
$$;

CREATE FUNCTION checklist.capability_intersection(lhs jsonb, rhs jsonb)
RETURNS jsonb
LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog, checklist AS $$
    SELECT CASE
        WHEN jsonb_typeof(lhs) IS DISTINCT FROM 'array' OR jsonb_typeof(rhs) IS DISTINCT FROM 'array'
            THEN '[]'::jsonb
        WHEN (lhs ? 'full' AND lhs <> '["full"]'::jsonb)
          OR (rhs ? 'full' AND rhs <> '["full"]'::jsonb) THEN '[]'::jsonb
        WHEN lhs = '["full"]'::jsonb THEN rhs
        WHEN rhs = '["full"]'::jsonb THEN lhs
        ELSE (SELECT COALESCE(jsonb_agg(name ORDER BY name), '[]'::jsonb)
              FROM jsonb_array_elements_text(lhs) AS capabilities(name)
              WHERE rhs ? name)
    END
$$;

CREATE OR REPLACE FUNCTION checklist.object_authority(
    issuer text, project text, owner boolean, required_role text, action text, needs_write boolean
) RETURNS TABLE(principal text, issuer_generation bigint, grant_generation bigint, epoch bigint, incarnation uuid)
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    workspace text;
    expand_full boolean := required_role = 'worker';
BEGIN
    IF NOT pg_try_advisory_xact_lock_shared(4849322660381414401) THEN RETURN; END IF;

    SELECT install.authority_epoch, install.incarnation INTO epoch, incarnation
    FROM checklist.installation install
    WHERE install.singleton AND install.admission_mode = 'writable' AND NOT pg_is_in_recovery()
      AND NOT EXISTS (SELECT 1 FROM checklist.promotion_boundary WHERE promoted_at IS NULL);
    IF NOT FOUND THEN RETURN; END IF;

    SELECT binding.principal, binding.generation INTO principal, issuer_generation
    FROM checklist.issuer_bindings binding
    WHERE binding.id = issuer AND binding.revoked_at IS NULL
      AND binding.kind = CASE WHEN owner THEN 'owner_device' ELSE 'agent_session' END
    FOR SHARE;
    IF NOT FOUND THEN RETURN; END IF;

    SELECT grant_row.generation, grant_row.workspace_id INTO grant_generation, workspace
    FROM checklist.project_grants grant_row
    WHERE grant_row.issuer_id = issuer AND grant_row.project_id = project AND grant_row.revoked_at IS NULL
    FOR SHARE;
    IF NOT FOUND THEN RETURN; END IF;

    IF owner THEN
        IF workspace IS NULL THEN RETURN NEXT; END IF;
        RETURN;
    END IF;

    PERFORM 1 FROM checklist.sessions s
    JOIN checklist.identity_broker_sessions b ON b.session_id = s.id
    JOIN checklist.workspace_grants w ON w.id = b.workspace_id AND w.machine_id = s.machine_id
    JOIN checklist.issuer_bindings machine ON machine.id = w.machine_id
    JOIN checklist.identity_machines im ON im.issuer_id = machine.id
    JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id = w.id
    JOIN checklist.project_grants mg ON mg.project_id = w.project_id AND mg.issuer_id = machine.id
    JOIN checklist.project_grants ag ON ag.project_id = w.project_id AND ag.issuer_id = s.id
    WHERE s.id = issuer AND s.authorization_generation = issuer_generation
      AND s.state = 'active' AND s.ended_at IS NULL
      AND w.project_id = project AND w.id = workspace AND w.revision = b.workspace_revision AND w.revoked_at IS NULL
      AND b.attestation->>'workspace_id' = w.id AND b.attestation->>'root_ref' = w.root_ref
      AND b.attestation->>'root_fingerprint' = encode(w.root_fingerprint, 'hex')
      AND b.attestation->>'binding_scope' = w.binding_scope
      AND im.providers ? (b.attestation->>'provider')
      AND machine.kind = 'machine' AND machine.revoked_at IS NULL AND machine.generation = b.machine_generation
      AND mg.generation = b.machine_grant_generation AND mg.revoked_at IS NULL
      AND (mg.workspace_id IS NULL OR mg.workspace_id = w.id)
      AND (NOT needs_write OR w.permission = 'write')
      AND (b.attestation->'roles') ? required_role
      AND checklist.capability_allows(b.attestation->'capabilities', action, expand_full)
      AND checklist.capability_allows(ag.capabilities, action, expand_full)
      AND checklist.capability_allows(wc.capabilities, action, expand_full)
      -- The machine grant is a ceiling for the role and capabilities bound above.
      AND checklist.capability_allows(mg.capabilities, action, true)
    FOR SHARE OF s,b,w,machine,im,wc,mg,ag;
    IF FOUND THEN RETURN NEXT; END IF;
END
$$;
