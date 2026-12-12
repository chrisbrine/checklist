WITH machine AS MATERIALIZED (
    SELECT issuer_id, owner_capabilities, all_projects, providers
    FROM checklist.identity_machines
    WHERE issuer_id=$1
    FOR UPDATE
), prior_projects AS MATERIALIZED (
    SELECT g.project_id, g.workspace_id, g.generation, g.capabilities
    FROM checklist.project_grants g
    JOIN machine m ON m.issuer_id=g.issuer_id
    WHERE g.revoked_at IS NULL
    ORDER BY g.project_id
    FOR UPDATE OF g
), prior_workspaces AS MATERIALIZED (
    SELECT w.id, w.project_id, w.revision, w.root_ref, w.root_fingerprint,
           w.binding_scope, p.generation AS machine_generation, c.capabilities
    FROM checklist.workspace_grants w
    JOIN machine m ON m.issuer_id=w.machine_id
    JOIN prior_projects p ON p.project_id=w.project_id AND (p.workspace_id IS NULL OR p.workspace_id=w.id)
    JOIN checklist.identity_workspace_capabilities c ON c.workspace_id=w.id
    WHERE w.revoked_at IS NULL
    ORDER BY w.id
    FOR SHARE OF w FOR UPDATE OF c
), live_sessions AS MATERIALIZED (
    SELECT b.session_id, w.project_id AS primary_project, w.machine_generation, b.owner_capabilities,
           w.binding_scope, b.attestation->'roles' ? 'worker'
             AND (b.attestation->>'parent_session' IS NULL AND b.attestation->>'subagent' IS NULL
               OR (checklist.container_scope(w.binding_scope) AND b.attestation->>'parent_session' IS NOT NULL
                   AND b.attestation->>'subagent' IS NOT NULL
                   AND b.attestation->'capabilities'='["full"]')) AS override_worker
    FROM checklist.identity_broker_sessions b
    JOIN checklist.sessions s ON s.id=b.session_id AND s.machine_id=$1
    JOIN checklist.issuer_bindings caller ON caller.id=s.id AND caller.principal=s.principal
        AND caller.generation=s.authorization_generation AND caller.kind='agent_session'
        AND caller.revoked_at IS NULL
    JOIN prior_workspaces w ON w.id=b.workspace_id AND w.machine_generation=b.machine_grant_generation
        AND w.revision=b.workspace_revision AND b.attestation->>'workspace_id'=w.id
        AND b.attestation->>'binding_scope'=w.binding_scope AND b.attestation->>'root_ref'=w.root_ref
        AND b.attestation->>'root_fingerprint'=encode(w.root_fingerprint,'hex')
    JOIN checklist.project_grants pg_primary ON pg_primary.project_id=w.project_id
        AND pg_primary.issuer_id=s.id AND pg_primary.workspace_id=w.id AND pg_primary.revoked_at IS NULL
    JOIN machine m ON m.providers ? (b.attestation->>'provider')
    WHERE b.machine_generation=$3 AND s.state='active' AND s.ended_at IS NULL
), prior_sessions AS MATERIALIZED (
    SELECT s.*, g.project_id, g.generation, g.capabilities
    FROM live_sessions s
    JOIN checklist.project_grants g ON g.issuer_id=s.session_id
    JOIN prior_projects p ON p.project_id=g.project_id
    JOIN checklist.session_projects sp ON sp.project_id=g.project_id AND sp.session_id=s.session_id
        AND sp.workspace_id IS NOT DISTINCT FROM g.workspace_id
    WHERE sp.status='active' AND g.revoked_at IS NULL
      AND (g.project_id=s.primary_project OR checklist.container_scope(s.binding_scope))
    ORDER BY s.session_id,g.project_id
    FOR SHARE OF sp FOR UPDATE OF g
), desired_sessions AS (
    SELECT s.*, CASE WHEN s.override_worker THEN $2::jsonb END AS desired_override,
           CASE WHEN s.override_worker THEN $2::jsonb
                ELSE checklist.capability_intersection(s.capabilities,$2::jsonb) END AS desired_capabilities
    FROM prior_sessions s
), changed_machine AS (
    UPDATE checklist.identity_machines m SET owner_capabilities=$2,all_projects=COALESCE($5,p.all_projects)
    FROM machine p
    WHERE m.issuer_id=p.issuer_id
      AND ($5::boolean IS NOT NULL OR EXISTS (SELECT FROM prior_projects))
      AND (p.owner_capabilities IS DISTINCT FROM $2 OR ($5 IS NOT NULL AND p.all_projects<>$5))
    RETURNING m.issuer_id
), changed_projects AS (
    UPDATE checklist.project_grants g SET capabilities=$2,generation=p.generation+1
    FROM prior_projects p
    WHERE g.issuer_id=$1 AND g.project_id=p.project_id
      AND (p.capabilities IS DISTINCT FROM $2 OR EXISTS (SELECT FROM changed_machine))
    RETURNING g.project_id,g.generation
), changed_workspaces AS (
    UPDATE checklist.identity_workspace_capabilities c SET capabilities=$2
    FROM prior_workspaces w
    WHERE c.workspace_id=w.id AND w.capabilities IS DISTINCT FROM $2
    RETURNING c.workspace_id
), changed_brokers AS (
    UPDATE checklist.identity_broker_sessions b
    SET machine_grant_generation=COALESCE(p.generation,s.machine_generation),
        owner_capabilities=s.desired_override
    FROM desired_sessions s LEFT JOIN changed_projects p ON p.project_id=s.project_id
    WHERE b.session_id=s.session_id AND s.project_id=s.primary_project AND (p.generation IS NOT NULL OR s.owner_capabilities IS DISTINCT FROM s.desired_override)
    RETURNING b.session_id
), changed_sessions AS (
    UPDATE checklist.project_grants g SET capabilities=s.desired_capabilities,generation=s.generation+1
    FROM desired_sessions s LEFT JOIN changed_projects p ON p.project_id=s.project_id
    WHERE g.issuer_id=s.session_id AND g.project_id=s.project_id
      AND (p.generation IS NOT NULL OR s.capabilities IS DISTINCT FROM s.desired_capabilities
           OR s.owner_capabilities IS DISTINCT FROM s.desired_override)
    RETURNING g.issuer_id,g.project_id
), counts AS (
    SELECT (SELECT count(*) FROM prior_projects) AS projects,
           (SELECT count(*) FROM prior_workspaces) AS workspaces,
           (SELECT count(DISTINCT session_id) FROM prior_sessions) AS sessions
), history AS (
    INSERT INTO checklist.machine_capability_history
        (owner_proof_id,issuer_id,previous_capabilities,capabilities,project_count,workspace_count,session_count)
    SELECT $4,m.issuer_id,jsonb_build_object(
        'owner_capabilities',m.owner_capabilities,
        'all_projects',m.all_projects,
        'project_grants',COALESCE((SELECT jsonb_agg(to_jsonb(p) ORDER BY p.project_id)
            FROM prior_projects p JOIN changed_projects c ON c.project_id=p.project_id),'[]'::jsonb),
        'workspaces',COALESCE((SELECT jsonb_agg(jsonb_build_object('workspace_id',w.id,'capabilities',w.capabilities)
                ORDER BY w.id)
            FROM prior_workspaces w JOIN changed_workspaces c ON c.workspace_id=w.id),'[]'::jsonb),
        'session_grants',COALESCE((SELECT jsonb_agg(jsonb_build_object('session_id',s.session_id,
                'project_id',s.project_id,'generation',s.generation,'capabilities',s.capabilities,
                'owner_capabilities',s.owner_capabilities) ORDER BY s.session_id,s.project_id)
            FROM prior_sessions s WHERE EXISTS (SELECT FROM changed_sessions c WHERE c.issuer_id=s.session_id AND c.project_id=s.project_id)
                                      OR EXISTS (SELECT FROM changed_brokers b WHERE b.session_id=s.session_id)),'[]'::jsonb)
    ),$2,c.projects,c.workspaces,c.sessions
    FROM machine m CROSS JOIN counts c
    WHERE EXISTS (SELECT FROM changed_machine) OR EXISTS (SELECT FROM changed_projects)
       OR EXISTS (SELECT FROM changed_workspaces) OR EXISTS (SELECT FROM changed_brokers)
       OR EXISTS (SELECT FROM changed_sessions)
    RETURNING owner_proof_id
)
SELECT jsonb_build_object('issuer_id',$1,'capabilities',$2,'changed',EXISTS (SELECT FROM history),
                          'project_count',projects,'workspace_count',workspaces,'session_count',sessions)
FROM counts WHERE projects>0 OR $5::boolean IS NOT NULL
