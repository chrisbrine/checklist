SELECT s.provider,b.attestation->>'binding_scope'
FROM checklist.sessions s
JOIN checklist.native_conversations n ON n.session_id=s.id AND n.issuer_lineage_id=s.machine_id
 AND n.provider=s.provider AND n.native_subagent_id IS NOT DISTINCT FROM s.native_subagent_id
JOIN checklist.session_projects p ON p.session_id=s.id AND p.project_id=$2
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id AND b.workspace_id=p.workspace_id
WHERE s.id=$1 AND s.state='active' AND s.ended_at IS NULL AND s.principal=$4
 AND s.authorization_generation=$3 AND p.generation=$3 AND p.status='active'
 AND b.attestation->>'provider'=s.provider AND b.attestation->>'native_installation'=s.native_installation
 AND b.attestation->>'conversation'=s.native_conversation_id
 AND b.attestation->>'subagent' IS NOT DISTINCT FROM s.native_subagent_id
 -- Owner decision, 6 December 2026: a full worker session holds every agent role.
 AND (b.attestation->'roles' ? 'orchestrator' OR (b.attestation->'roles' ? 'worker'
  AND COALESCE(b.owner_capabilities,b.attestation->'capabilities')='["full"]'::jsonb
  AND EXISTS(SELECT 1 FROM checklist.project_grants g
   JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=g.workspace_id
   WHERE g.issuer_id=s.id AND g.project_id=$2 AND g.workspace_id=b.workspace_id
    AND g.revoked_at IS NULL AND g.capabilities='["full"]'::jsonb AND wc.capabilities='["full"]'::jsonb)))
 AND NULLIF(b.attestation->>'binding_scope','') IS NOT NULL
