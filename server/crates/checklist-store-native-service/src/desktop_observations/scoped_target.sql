SELECT i.principal::text,g.generation::bigint
FROM checklist.sessions s
JOIN checklist.issuer_bindings i ON i.id=s.id AND i.kind='agent_session'
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
JOIN checklist.identity_machines m ON m.issuer_id=s.machine_id
JOIN checklist.session_projects sp ON sp.session_id=s.id AND sp.project_id=$1
JOIN checklist.projects p ON p.id=sp.project_id
JOIN checklist.workspace_grants bw ON bw.id=b.workspace_id AND bw.machine_id=s.machine_id
    AND bw.binding_scope=ANY($9) AND b.attestation->>'binding_scope'=bw.binding_scope
    AND bw.revision=b.workspace_revision AND bw.revoked_at IS NULL
JOIN checklist.project_grants pg_primary ON pg_primary.project_id=bw.project_id
    AND pg_primary.issuer_id=s.id AND pg_primary.workspace_id=bw.id AND pg_primary.revoked_at IS NULL
JOIN checklist.project_grants mg_primary ON mg_primary.issuer_id=s.machine_id AND mg_primary.project_id=bw.project_id
    AND mg_primary.generation=b.machine_grant_generation AND mg_primary.revoked_at IS NULL
    AND (mg_primary.workspace_id IS NULL OR mg_primary.workspace_id=bw.id)
JOIN checklist.project_grants mg ON mg.issuer_id=s.machine_id AND mg.project_id=sp.project_id
    AND mg.generation=$5 AND mg.revoked_at IS NULL
JOIN checklist.project_grants g ON g.issuer_id=s.id AND g.project_id=sp.project_id
    AND g.workspace_id IS NOT DISTINCT FROM sp.workspace_id AND g.revoked_at IS NULL
LEFT JOIN checklist.workspace_grants w ON w.id=sp.workspace_id AND w.project_id=sp.project_id
    AND w.machine_id=s.machine_id AND w.binding_scope=bw.binding_scope AND w.revoked_at IS NULL
    AND (w.id=bw.id OR checklist.container_scope(bw.binding_scope))
    AND (mg.workspace_id IS NULL OR mg.workspace_id=w.id)
WHERE s.id=$2 AND s.machine_id=$3 AND b.machine_generation=$4 AND s.provider=$6
    AND s.native_installation=$7 AND s.native_conversation_id=$8
    AND s.native_subagent_id IS NULL AND s.parent_session_id IS NULL
    AND (w.id IS NOT NULL OR (sp.workspace_id IS NULL AND mg.workspace_id IS NULL
         AND m.all_projects AND checklist.container_scope(bw.binding_scope) AND NOT p.archived))
    AND checklist.capability_allows(g.capabilities,'session_inbox',true)
    AND b.attestation->'roles' ? 'worker' AND m.providers ? $6
    AND i.generation=s.authorization_generation AND i.principal=s.principal AND i.revoked_at IS NULL
    AND sp.generation=$10 AND
        ((s.authorization_generation=$10 AND s.state IN ('active','connected')
          AND s.ended_at IS NULL AND sp.status='active')
         OR ($11 AND s.state='ended' AND s.details->>'native_closure_old_generation'=$10::bigint::text))
FOR UPDATE OF s FOR SHARE OF i,b,m,sp,bw,pg_primary,mg_primary,mg,g
