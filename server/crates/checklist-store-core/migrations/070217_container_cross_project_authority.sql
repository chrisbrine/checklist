ALTER TABLE checklist.identity_machines
    ADD COLUMN all_projects boolean NOT NULL DEFAULT false;

ALTER TABLE checklist.machine_capability_history
    DROP CONSTRAINT machine_capability_history_project_count_check,
    ADD CHECK (project_count >= 0);

CREATE FUNCTION checklist.container_scope(scope text) RETURNS boolean
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT scope IN ('claude_container','codex_container','gemini_container')
$$;

-- Serialize grants that span projects with project creation and container enrollment.
CREATE FUNCTION checklist.lock_container_project_grants() RETURNS void
LANGUAGE sql SET search_path = pg_catalog, checklist AS $$
    SELECT pg_advisory_xact_lock(4849322660381414417)
$$;

CREATE FUNCTION checklist.broker_primary(target_machine text, target_session text)
RETURNS TABLE(session_id text, machine_id text, session_generation bigint, workspace_id text,
              project_id text, attestation jsonb, owner_capabilities jsonb, binding_scope text,
              all_projects boolean, machine_generation bigint)
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
SELECT s.id AS session_id, s.machine_id, caller.generation AS session_generation,
       b.workspace_id, bw.project_id, b.attestation, b.owner_capabilities,
       bw.binding_scope, im.all_projects, machine.generation AS machine_generation
FROM checklist.identity_broker_sessions b
JOIN checklist.sessions s ON s.id=b.session_id
JOIN checklist.issuer_bindings caller ON caller.id=s.id AND caller.generation=s.authorization_generation AND caller.principal=s.principal
JOIN checklist.workspace_grants bw ON bw.id=b.workspace_id AND bw.machine_id=s.machine_id
JOIN checklist.issuer_bindings machine ON machine.id=s.machine_id
JOIN checklist.identity_machines im ON im.issuer_id=machine.id
JOIN checklist.project_grants mg ON mg.issuer_id=machine.id AND mg.project_id=bw.project_id
JOIN checklist.project_grants pg_primary ON pg_primary.issuer_id=s.id AND pg_primary.project_id=bw.project_id
WHERE s.state='active' AND s.ended_at IS NULL AND caller.kind='agent_session' AND caller.revoked_at IS NULL
  AND bw.revision=b.workspace_revision AND bw.revoked_at IS NULL
  AND b.attestation->>'workspace_id'=bw.id AND b.attestation->>'root_ref'=bw.root_ref
  AND b.attestation->>'root_fingerprint'=encode(bw.root_fingerprint,'hex')
  AND b.attestation->>'binding_scope'=bw.binding_scope
  AND im.providers ? (b.attestation->>'provider')
  AND machine.kind='machine' AND machine.revoked_at IS NULL AND machine.generation=b.machine_generation
  AND mg.generation=b.machine_grant_generation AND mg.revoked_at IS NULL
  AND (mg.workspace_id IS NULL OR mg.workspace_id=bw.id)
  AND pg_primary.workspace_id=bw.id AND pg_primary.revoked_at IS NULL
  AND (target_machine IS NULL OR s.machine_id=target_machine)
  AND (target_session IS NULL OR s.id=target_session)
$$;

CREATE FUNCTION checklist.broker_project_access(target_session text, target_project text)
RETURNS TABLE(session_id text, session_generation bigint, primary_project text, project_id text,
              generation bigint, workspace_id text, permission text, roles jsonb, attested jsonb,
              owner_capabilities jsonb, agent jsonb, workspace jsonb, machine jsonb)
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
SELECT b.session_id, b.session_generation, b.project_id AS primary_project, g.project_id,
       g.generation, g.workspace_id, w.permission, b.attestation->'roles' AS roles,
       b.attestation->'capabilities' AS attested, b.owner_capabilities,
       g.capabilities AS agent, wc.capabilities AS workspace, m.capabilities AS machine
FROM checklist.broker_primary(NULL,target_session) b
JOIN checklist.project_grants g ON g.issuer_id=b.session_id AND g.revoked_at IS NULL
JOIN checklist.workspace_grants w ON w.id=COALESCE(g.workspace_id,b.workspace_id)
    AND w.machine_id=b.machine_id AND w.binding_scope=b.binding_scope AND w.revoked_at IS NULL
JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
JOIN checklist.project_grants m ON m.issuer_id=b.machine_id AND m.project_id=g.project_id
    AND m.revoked_at IS NULL AND (m.workspace_id IS NULL OR m.workspace_id=w.id)
WHERE (target_project IS NULL OR g.project_id=target_project)
  AND ((g.workspace_id IS NOT NULL AND w.project_id=g.project_id
         AND (w.id=b.workspace_id OR checklist.container_scope(b.binding_scope)))
   OR (g.workspace_id IS NULL AND b.all_projects AND m.workspace_id IS NULL
         AND checklist.container_scope(b.binding_scope)
         AND EXISTS (SELECT FROM checklist.projects p WHERE p.id=g.project_id AND NOT p.archived))
  )
$$;

CREATE FUNCTION checklist.live_object_project(issuer text, project text) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, checklist AS $$
    SELECT EXISTS (
        SELECT FROM checklist.projects p
        JOIN checklist.project_grants g ON g.project_id=p.id AND g.issuer_id=issuer
        WHERE p.id=project AND NOT p.archived AND g.workspace_id IS NULL AND g.revoked_at IS NULL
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

    SELECT caller.principal,caller.generation,i.authority_epoch,i.incarnation
    INTO principal,issuer_generation,epoch,incarnation
    FROM checklist.issuer_bindings caller CROSS JOIN checklist.installation i
    WHERE caller.id=issuer AND caller.revoked_at IS NULL
      AND caller.kind=CASE WHEN owner THEN 'owner_device' ELSE 'agent_session' END
      AND i.singleton AND i.admission_mode='writable' AND NOT pg_is_in_recovery()
      AND NOT EXISTS (SELECT FROM checklist.promotion_boundary WHERE promoted_at IS NULL)
    FOR SHARE OF caller;
    IF NOT FOUND THEN RETURN; END IF;

    -- Grant replacement locks the broker binding before the agent grant.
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
    JOIN checklist.sessions s ON s.id=b.session_id
    JOIN checklist.workspace_grants bw ON bw.id=b.workspace_id AND bw.machine_id=s.machine_id
    JOIN checklist.issuer_bindings machine ON machine.id=s.machine_id
    JOIN checklist.identity_machines im ON im.issuer_id=machine.id
    JOIN checklist.project_grants mg_primary ON mg_primary.project_id=bw.project_id
        AND mg_primary.issuer_id=machine.id AND mg_primary.generation=b.machine_grant_generation
        AND mg_primary.revoked_at IS NULL AND (mg_primary.workspace_id IS NULL OR mg_primary.workspace_id=bw.id)
    JOIN checklist.project_grants pg_primary ON pg_primary.project_id=bw.project_id
        AND pg_primary.issuer_id=s.id AND pg_primary.workspace_id=bw.id AND pg_primary.revoked_at IS NULL
    JOIN checklist.project_grants g ON g.project_id=project AND g.issuer_id=s.id
    JOIN checklist.workspace_grants w ON w.id=COALESCE(scoped_workspace,bw.id)
        AND w.machine_id=s.machine_id AND w.binding_scope=bw.binding_scope AND w.revoked_at IS NULL
    JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
    JOIN checklist.project_grants mg ON mg.project_id=project AND mg.issuer_id=machine.id
        AND mg.revoked_at IS NULL AND (mg.workspace_id IS NULL OR mg.workspace_id=w.id)
    WHERE s.id=issuer AND s.authorization_generation=issuer_generation AND s.principal=object_authority.principal
      AND s.state='active' AND s.ended_at IS NULL
      AND bw.revision=b.workspace_revision AND bw.revoked_at IS NULL
      AND b.attestation->>'workspace_id'=bw.id AND b.attestation->>'root_ref'=bw.root_ref
      AND b.attestation->>'root_fingerprint'=encode(bw.root_fingerprint,'hex')
      AND b.attestation->>'binding_scope'=bw.binding_scope
      AND im.providers ? (b.attestation->>'provider')
      AND machine.kind='machine' AND machine.revoked_at IS NULL AND machine.generation=b.machine_generation
      AND ((scoped_workspace IS NOT NULL AND w.project_id=project
               AND (w.id=bw.id OR checklist.container_scope(bw.binding_scope)))
           OR (scoped_workspace IS NULL AND im.all_projects AND mg.workspace_id IS NULL
               AND checklist.container_scope(bw.binding_scope) AND checklist.live_object_project(issuer,project)))
      AND (NOT needs_write OR w.permission='write')
      AND checklist.capability_allows(mg.capabilities,action,true)
      AND ((b.attestation->'roles' ? required_role
            AND checklist.broker_capability_allows(b.attestation->'capabilities',b.owner_capabilities,action,worker)
            AND checklist.capability_allows(g.capabilities,action,worker)
            AND checklist.capability_allows(wc.capabilities,action,worker))
        OR (required_role IN ('reviewer','orchestrator') AND b.attestation->'roles' ? 'worker' AND action<>'full'
            AND (CASE WHEN action='codex_handoff_report' THEN b.attestation->'capabilities'
                      ELSE COALESCE(b.owner_capabilities,b.attestation->'capabilities') END)='["full"]'
            AND g.capabilities='["full"]' AND wc.capabilities='["full"]'))
    FOR SHARE OF s,bw,machine,im,mg_primary,pg_primary,w,wc,mg;
    IF FOUND THEN RETURN NEXT; END IF;
END
$$;

CREATE OR REPLACE FUNCTION checklist.effective_object_role(
    issuer_id text, project_id text, capability text
) RETURNS text
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT CASE
        WHEN capability <> 'review_evidence_add' THEN 'worker'
        WHEN EXISTS (
            SELECT FROM checklist.broker_project_access(issuer_id,project_id) a
            WHERE a.roles ? 'worker' AND COALESCE(a.owner_capabilities,a.attested)='["full"]'
              AND a.agent='["full"]' AND a.workspace='["full"]'
        ) THEN 'worker'
        ELSE 'reviewer'
    END
$$;

-- Machine grants shared by several physical roots have a NULL workspace_id
-- too. Use the workspace records to identify grants derived from all_projects.
CREATE FUNCTION checklist.add_all_project_machine_grants(
    target_machine text, target_project text, restore_access boolean
) RETURNS void
LANGUAGE sql SET search_path = pg_catalog, checklist AS $$
    INSERT INTO checklist.project_grants AS g(project_id,issuer_id,generation,capabilities)
    SELECT p.id, im.issuer_id, 1,
           COALESCE(im.owner_capabilities, CASE WHEN caps.values ? 'full' THEN '["full"]' ELSE caps.values END,
                    '["full"]')
    FROM checklist.identity_machines im
    JOIN checklist.issuer_bindings i ON i.id=im.issuer_id AND i.kind='machine' AND i.revoked_at IS NULL
    CROSS JOIN checklist.projects p
    CROSS JOIN LATERAL (
        SELECT jsonb_agg(DISTINCT cap ORDER BY cap) AS values
        FROM checklist.workspace_grants w
        JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
        CROSS JOIN LATERAL jsonb_array_elements_text(wc.capabilities) cap
        WHERE w.machine_id=i.id AND w.revoked_at IS NULL
    ) caps
    WHERE im.all_projects AND NOT p.archived
      AND (target_machine IS NULL OR im.issuer_id=target_machine)
      AND (target_project IS NULL OR p.id=target_project)
      AND NOT EXISTS (SELECT FROM checklist.workspace_grants w WHERE w.machine_id=i.id AND w.project_id=p.id)
    ORDER BY im.issuer_id,p.id
    ON CONFLICT (project_id,issuer_id) DO UPDATE
    SET generation=g.generation+1,capabilities=excluded.capabilities,revoked_at=NULL
    WHERE restore_access AND g.workspace_id IS NULL AND g.revoked_at IS NOT NULL
$$;

CREATE FUNCTION checklist.add_container_session_projects(
    target_machine text, target_project text, target_session text, restore_access boolean
) RETURNS void
LANGUAGE sql SET search_path = pg_catalog, checklist AS $$
    WITH candidates AS (
        SELECT b.session_id, b.session_generation, mg.project_id, w.id AS workspace_id,
               checklist.capability_intersection(
                   checklist.capability_intersection(
                       COALESCE(b.owner_capabilities,b.attestation->'capabilities'),wc.capabilities
                   ),mg.capabilities
               ) AS capabilities
        FROM checklist.broker_primary(target_machine,target_session) b
        JOIN checklist.project_grants mg ON mg.issuer_id=b.machine_id AND mg.revoked_at IS NULL
        JOIN checklist.projects p ON p.id=mg.project_id
        LEFT JOIN LATERAL (
            SELECT w.id FROM checklist.workspace_grants w
            WHERE w.machine_id=b.machine_id AND w.project_id=mg.project_id
              AND w.binding_scope=b.binding_scope AND w.revoked_at IS NULL
              AND (mg.workspace_id IS NULL OR mg.workspace_id=w.id)
            ORDER BY (w.permission='write') DESC,w.id LIMIT 1
        ) w ON true
        JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=COALESCE(w.id,b.workspace_id)
        WHERE checklist.container_scope(b.binding_scope) AND mg.project_id<>b.project_id
          AND (target_project IS NULL OR mg.project_id=target_project)
          AND (w.id IS NOT NULL OR (b.all_projects AND mg.workspace_id IS NULL AND NOT p.archived))
    ), added AS (
        INSERT INTO checklist.project_grants AS g(project_id,issuer_id,generation,workspace_id,capabilities)
        SELECT project_id,session_id,1,workspace_id,capabilities FROM candidates ORDER BY session_id,project_id
        ON CONFLICT (project_id,issuer_id) DO UPDATE
        SET generation=g.generation+1+
                (SELECT c.session_generation FROM candidates c
                 WHERE c.session_id=g.issuer_id AND c.project_id=g.project_id),
            workspace_id=excluded.workspace_id,
            capabilities=CASE WHEN g.revoked_at IS NULL
                THEN checklist.capability_intersection(g.capabilities,excluded.capabilities)
                ELSE excluded.capabilities END,
            revoked_at=NULL
        WHERE g.workspace_id IS NULL
          AND (g.revoked_at IS NULL AND excluded.workspace_id IS NOT NULL
               OR g.revoked_at IS NOT NULL AND restore_access)
        RETURNING project_id,issuer_id,workspace_id
    ), numbered AS (
        SELECT a.*,c.session_generation,
               COALESCE((SELECT max(sp.inbox_ordinal) FROM checklist.session_projects sp
                         WHERE sp.session_id=a.issuer_id),-1)
                 + row_number() OVER (PARTITION BY a.issuer_id ORDER BY a.project_id) AS ordinal
        FROM added a JOIN candidates c ON c.session_id=a.issuer_id AND c.project_id=a.project_id
    )
    INSERT INTO checklist.session_projects AS sp(project_id,session_id,workspace_id,generation,status,inbox_ordinal)
    SELECT project_id,issuer_id,workspace_id,session_generation,'active',ordinal FROM numbered
    ON CONFLICT (project_id,session_id) DO UPDATE
    SET workspace_id=excluded.workspace_id,generation=excluded.generation,status='active'
$$;

CREATE FUNCTION checklist.revoke_all_project_grants(target_machine text) RETURNS void
LANGUAGE sql SET search_path = pg_catalog, checklist AS $$
    WITH machine_grants AS (
        UPDATE checklist.project_grants g
        SET generation=g.generation+1,revoked_at=clock_timestamp()
        WHERE g.issuer_id=target_machine AND g.workspace_id IS NULL AND g.revoked_at IS NULL
          AND NOT EXISTS (SELECT FROM checklist.workspace_grants w
                          WHERE w.machine_id=target_machine AND w.project_id=g.project_id)
    ), session_grants AS (
        UPDATE checklist.project_grants g
        SET generation=g.generation+1,revoked_at=clock_timestamp()
        FROM checklist.sessions s
        JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
        WHERE g.issuer_id=s.id AND s.machine_id=target_machine
          AND checklist.container_scope(b.attestation->>'binding_scope')
          AND g.workspace_id IS NULL AND g.revoked_at IS NULL
        RETURNING g.project_id,g.issuer_id
    )
    UPDATE checklist.session_projects sp SET status='revoked'
    FROM session_grants g WHERE sp.project_id=g.project_id AND sp.session_id=g.issuer_id
$$;

SELECT checklist.add_container_session_projects(NULL,NULL,NULL,false);
