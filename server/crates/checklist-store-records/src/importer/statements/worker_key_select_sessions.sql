SELECT ik.public_key FROM checklist.sessions s
JOIN checklist.issuer_bindings i ON i.id=s.id AND i.kind='agent_session'
JOIN checklist.issuer_bindings m ON m.id=s.machine_id AND m.kind='machine'
JOIN checklist.issuer_keys ik ON ik.issuer_id=m.id AND ik.generation=m.generation
JOIN checklist.identity_machines host ON host.issuer_id=m.id AND host.providers ? s.provider
JOIN checklist.project_grants g ON g.issuer_id=s.id
JOIN checklist.workspace_grants w ON w.id=g.workspace_id AND w.project_id=g.project_id AND w.machine_id=m.id
JOIN checklist.session_projects sp ON sp.session_id=s.id AND sp.project_id=g.project_id
JOIN checklist.native_conversations n ON n.session_id=s.id AND n.provider=s.provider
   AND n.native_conversation_id=$13 AND n.issuer_lineage_id=m.id
   AND n.native_subagent_id IS NOT DISTINCT FROM s.native_subagent_id
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
   AND b.workspace_id=w.id AND b.workspace_revision=w.revision AND b.machine_generation=m.generation
JOIN checklist.project_grants mg ON mg.project_id=g.project_id AND mg.issuer_id=m.id
   AND (mg.workspace_id IS NULL OR mg.workspace_id=w.id)
   AND mg.generation=b.machine_grant_generation AND mg.revoked_at IS NULL
   AND b.attestation->>'root_ref'=w.root_ref
   AND b.attestation->>'root_fingerprint'=encode(w.root_fingerprint,'hex')
   AND b.attestation->>'binding_scope'=w.binding_scope
WHERE s.id=$1 AND s.principal=$2 AND i.principal=s.principal AND s.state='active'
  AND s.authorization_generation=$3 AND i.generation=$3
  AND (s.details->>'legacy_authorization_frontier')::bigint=$12
  AND g.project_id=$4 AND w.id=$5 AND sp.workspace_id=w.id AND sp.status='active'
  AND g.generation=$14 AND sp.generation=$14
  AND m.id=$6 AND m.generation=$7 AND s.provider=$8 AND s.native_installation=$9
  AND s.native_conversation_id=$10 AND s.native_subagent_id IS NOT DISTINCT FROM $11
  AND i.revoked_at IS NULL AND m.revoked_at IS NULL AND g.revoked_at IS NULL AND w.revoked_at IS NULL
  AND ik.purpose='machine_attestation' AND ik.revoked_at IS NULL
FOR SHARE OF s,i,m,ik,host,g,w,sp,n,b,mg
