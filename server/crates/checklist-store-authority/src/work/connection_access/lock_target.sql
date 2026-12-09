SELECT s.state,sp.status AS project_state,s.details,w.binding_scope::text AS domain
FROM checklist.session_projects sp
JOIN checklist.sessions s ON s.id=sp.session_id
JOIN checklist.issuer_bindings i ON i.id=s.id AND i.kind='agent_session'
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id AND b.workspace_id=sp.workspace_id
JOIN checklist.issuer_bindings m ON m.id=s.machine_id AND m.kind='machine'
JOIN checklist.project_grants sg ON sg.issuer_id=s.id AND sg.project_id=sp.project_id
JOIN checklist.project_grants mg ON mg.issuer_id=m.id AND mg.project_id=sp.project_id
JOIN checklist.workspace_grants w ON w.id=sp.workspace_id AND w.id=sg.workspace_id
  AND w.machine_id=m.id AND w.project_id=sp.project_id
JOIN checklist.tickets t ON t.project_id=sp.project_id AND t.id=$2 AND NOT t.purged AND NOT t.trashed
WHERE sp.project_id=$1 AND s.id=$3 AND s.native_installation=$4
  AND s.authorization_generation=$5 AND i.generation=$5 AND sp.generation=$5 AND s.revision=$6
  AND i.principal=s.principal AND s.provider IN ('codex','claude','gemini')
  AND s.native_conversation_id IS NOT NULL AND s.native_subagent_id IS NULL AND s.parent_session_id IS NULL
  AND i.revoked_at IS NULL AND m.revoked_at IS NULL AND sg.revoked_at IS NULL AND mg.revoked_at IS NULL
  AND w.revoked_at IS NULL AND b.attestation->'roles' ? 'worker'
  AND b.workspace_revision=w.revision AND b.machine_generation=m.generation AND b.machine_grant_generation=mg.generation
  AND w.binding_scope=b.attestation->>'binding_scope'
  AND (sp.status='active' AND s.state IN ('active','connected') AND s.ended_at IS NULL
    OR sp.status='owner_disconnected' AND s.state IN ('fenced','active'))
  AND (EXISTS (
    SELECT FROM checklist.workflow_records r WHERE r.project_id=sp.project_id AND r.task_id=t.id
      AND r.family='task_session' AND r.parent_id=s.id AND r.state='linked'
      AND r.details->>'session_authorization_generation'=CASE WHEN sp.status='active' THEN $5::bigint::text
        ELSE s.details->>'owner_disconnect_generation' END
  ) OR EXISTS (
    SELECT FROM checklist.attempts a WHERE a.project_id=sp.project_id AND a.task_id=t.id AND a.session_id=s.id
      AND a.authorization_generation::text=CASE WHEN sp.status='active' THEN $5::bigint::text
        ELSE s.details->>'owner_disconnect_generation' END
  ))
FOR UPDATE OF i,s,sp FOR SHARE OF m,b,w,sg,mg
