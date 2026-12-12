-- Carry only the live generation. A later enrollment cannot revive a fenced
-- attempt. Reservations and policy state belong to the same attempt ID.
UPDATE checklist.attempts a SET authorization_generation=$3
FROM checklist.sessions s
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
CROSS JOIN LATERAL checklist.broker_project_access(s.id,NULL) access
JOIN checklist.workspace_grants w ON w.id=COALESCE(access.workspace_id,b.workspace_id)
JOIN checklist.issuer_bindings worker ON worker.id=s.id AND worker.principal=s.principal
CROSS JOIN checklist.installation i
WHERE s.id=$1 AND a.session_id=s.id AND a.principal=s.principal AND a.project_id=access.project_id
  AND s.state='active' AND s.ended_at IS NULL AND s.authorization_generation=$2
  AND worker.kind='agent_session' AND worker.generation=$2 AND worker.revoked_at IS NULL
  AND a.state='active' AND a.authorization_generation=$2
  AND a.details->'policy_authority_revoked' IS DISTINCT FROM 'true'::jsonb
  AND a.authority_incarnation=i.incarnation AND a.authority_epoch=i.authority_epoch
  AND a.details->>'installation'=s.native_installation
  AND a.details->>'execution_domain'=w.binding_scope
  AND a.details->>'workspace_id'=w.id
  AND a.details->>'workspace_revision'=w.revision::text;
