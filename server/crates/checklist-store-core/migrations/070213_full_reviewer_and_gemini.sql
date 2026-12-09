-- Allow full worker sessions to pass object_copy_authority for review_evidence_add
-- (matching full_roles.sql and check_agent_project) and add gemini_container to
-- native_proof_level.

CREATE FUNCTION checklist.effective_object_role(
    issuer_id text, project_id text, capability text
) RETURNS text
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT CASE
        WHEN capability <> 'review_evidence_add' THEN 'worker'
        WHEN EXISTS (
            SELECT 1 FROM checklist.identity_broker_sessions b
            JOIN checklist.project_grants g
              ON g.issuer_id = b.session_id AND g.project_id = effective_object_role.project_id
             AND g.workspace_id = b.workspace_id AND g.revoked_at IS NULL
            JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id = g.workspace_id
            WHERE b.session_id = effective_object_role.issuer_id
              AND (b.attestation->'roles') ? 'worker'
              AND COALESCE(b.owner_capabilities, b.attestation->'capabilities') = '["full"]'::jsonb
              AND g.capabilities = '["full"]'::jsonb
              AND wc.capabilities = '["full"]'::jsonb
        ) THEN 'worker'
        ELSE 'reviewer'
    END
$$;

CREATE OR REPLACE FUNCTION checklist.fence_object_copy() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    target record;
    required_role text;
BEGIN
    SELECT o.project_id, o.ticket_id, o.object_series_id, i.kind INTO STRICT target
    FROM checklist.objects o JOIN checklist.issuer_bindings i ON i.id = NEW.issuer_id
    WHERE o.id = NEW.object_id;
    required_role := checklist.effective_object_role(NEW.issuer_id, target.project_id, NEW.capability);
    PERFORM 1 FROM checklist.object_authority(
        NEW.issuer_id, target.project_id, target.kind = 'owner_device', required_role, NEW.capability, true
    ) a
    WHERE a.principal = NEW.principal AND a.issuer_generation = NEW.issuer_generation
      AND a.grant_generation = NEW.grant_generation AND a.epoch = NEW.authority_epoch
      AND a.incarnation = NEW.incarnation;
    IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'object copy authority changed'; END IF;
    IF checklist.effective_object_role(NEW.issuer_id, target.project_id, NEW.capability) <> required_role THEN
        RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'object copy authority changed';
    END IF;
    PERFORM checklist.enforce_object_copy_target(
        target.project_id, target.ticket_id, target.object_series_id, NEW.ticket_revision, NEW.previous_object_id
    );
    RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION checklist.native_proof_level(location jsonb, binding_scope text) RETURNS text
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE
        WHEN location->>'proof_level' = 'app_level' THEN 'app_level'
        WHEN binding_scope IN ('claude_cli','codex_cli') THEN 'isolated'
        WHEN binding_scope IN ('claude_container','codex_container','gemini_container') THEN 'container_host'
    END
$$;
