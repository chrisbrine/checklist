SELECT a.task_id::text AS task,a.phase,a.revision::bigint,a.details,a.token_verifier::bytea AS verifier
FROM checklist.attempts a
JOIN checklist.identity_broker_sessions b ON b.session_id=a.session_id
WHERE a.project_id=$1 AND a.id=$2 AND a.principal=$3 AND a.authority_incarnation=$4
  AND a.authority_epoch=$5 AND a.session_id=$6 AND a.authorization_generation=$7
  AND a.state='active' AND a.token_verifier IS NOT NULL
  AND a.details->>'workspace_id'=b.workspace_id
  AND a.details->>'workspace_revision'=b.workspace_revision::text
  AND a.details->>'installation'=b.attestation->>'native_installation'
  AND a.details->>'execution_domain'=b.attestation->>'binding_scope'
FOR UPDATE OF a
