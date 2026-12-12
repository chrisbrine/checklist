SELECT s.provider,b.attestation->>'binding_scope'
FROM checklist.sessions s
JOIN checklist.native_conversations n ON n.session_id=s.id AND n.issuer_lineage_id=s.machine_id
 AND n.provider=s.provider AND n.native_subagent_id IS NOT DISTINCT FROM s.native_subagent_id
JOIN checklist.session_projects p ON p.session_id=s.id AND p.project_id=$2
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
JOIN checklist.issuer_bindings machine ON machine.id=s.machine_id AND machine.kind='machine'
 AND machine.generation=b.machine_generation AND machine.revoked_at IS NULL
JOIN checklist.identity_machines im ON im.issuer_id=machine.id AND im.providers ? s.provider
JOIN checklist.workspace_grants bw ON bw.id=b.workspace_id AND bw.machine_id=machine.id
 AND bw.revision=b.workspace_revision AND bw.revoked_at IS NULL AND bw.binding_scope=b.attestation->>'binding_scope'
JOIN checklist.identity_workspace_capabilities bwc ON bwc.workspace_id=bw.id
JOIN checklist.project_grants pg_primary ON pg_primary.project_id=bw.project_id
    AND pg_primary.issuer_id=s.id AND pg_primary.workspace_id=bw.id AND pg_primary.revoked_at IS NULL
JOIN checklist.project_grants mg_primary ON mg_primary.issuer_id=machine.id AND mg_primary.project_id=bw.project_id
 AND mg_primary.generation=b.machine_grant_generation AND mg_primary.revoked_at IS NULL
 AND (mg_primary.workspace_id IS NULL OR mg_primary.workspace_id=bw.id)
JOIN checklist.project_grants mg ON mg.issuer_id=machine.id AND mg.project_id=$2 AND mg.revoked_at IS NULL
JOIN checklist.projects proj ON proj.id=$2
LEFT JOIN checklist.workspace_grants w ON w.id=p.workspace_id AND w.project_id=$2 AND w.machine_id=s.machine_id
 AND w.binding_scope=bw.binding_scope AND w.revoked_at IS NULL
 AND (w.id=bw.id OR checklist.container_scope(bw.binding_scope))
 AND (mg.workspace_id IS NULL OR mg.workspace_id=w.id)
LEFT JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
WHERE s.id=$1 AND s.state='active' AND s.ended_at IS NULL AND s.principal=$4
 AND s.authorization_generation=$3 AND p.generation=$3 AND p.status='active'
 AND (w.id IS NOT NULL OR (p.workspace_id IS NULL AND mg.workspace_id IS NULL
      AND im.all_projects AND checklist.container_scope(bw.binding_scope) AND NOT proj.archived))
 AND b.attestation->>'provider'=s.provider AND b.attestation->>'native_installation'=s.native_installation
 AND b.attestation->>'conversation'=s.native_conversation_id
 AND b.attestation->>'subagent' IS NOT DISTINCT FROM s.native_subagent_id
 -- Owner decision, 6 December 2026: a full worker session holds every agent role.
 AND (b.attestation->'roles' ? 'orchestrator' OR (b.attestation->'roles' ? 'worker'
  AND COALESCE(b.owner_capabilities,b.attestation->'capabilities')='["full"]'::jsonb
  AND EXISTS(SELECT 1 FROM checklist.project_grants g
   WHERE g.issuer_id=s.id AND g.project_id=$2 AND g.workspace_id IS NOT DISTINCT FROM p.workspace_id
    AND g.revoked_at IS NULL AND g.capabilities='["full"]'::jsonb AND COALESCE(wc.capabilities,bwc.capabilities)='["full"]'::jsonb)))
 AND NULLIF(b.attestation->>'binding_scope','') IS NOT NULL
FOR SHARE OF b,pg_primary
