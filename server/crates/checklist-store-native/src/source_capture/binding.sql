SELECT i.server_id, i.incarnation, clock_timestamp() AS now, a.principal::text,
       m.id::text AS machine, m.generation::bigint AS machine_generation,
       w.revision::bigint AS workspace_revision, k.public_key AS key,
       w.binding_scope::text AS binding_scope,
       checklist.native_proof_level(NULL, w.binding_scope::text) AS proof_level
FROM checklist.attempts a
JOIN checklist.sessions s ON s.id=a.session_id AND s.principal=a.principal
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
JOIN checklist.workspace_grants w ON w.id=b.workspace_id AND w.machine_id=s.machine_id
JOIN checklist.issuer_bindings m ON m.id=s.machine_id AND m.kind='machine'
JOIN checklist.issuer_keys k ON k.issuer_id=m.id AND k.generation=m.generation
    AND k.purpose='machine_attestation'
CROSS JOIN checklist.installation i
WHERE a.project_id=$1 AND s.id=$2 AND a.authorization_generation=$3
  AND s.authorization_generation=$3 AND a.task_id=$4 AND a.id=$5 AND a.revision=$6
  AND a.phase='implementation' AND a.state='active' AND a.parent_attempt_id IS NULL
  AND a.authority_incarnation=i.incarnation AND a.authority_epoch=i.authority_epoch
  AND a.details->>'workspace_id'=w.id::text AND a.details->'workspace_revision'=to_jsonb(w.revision)
  AND a.details->>'execution_domain'=w.binding_scope::text
  AND w.id=$7 AND w.root_fingerprint=$8 AND w.project_id=a.project_id AND w.permission='write'
  AND ((w.binding_scope IN ('codex_cli','codex_container') AND s.provider='codex')
    OR (w.binding_scope IN ('claude_cli','claude_container') AND s.provider='claude')
    OR (w.binding_scope = 'gemini_container' AND s.provider='gemini'))
  AND m.generation=b.machine_generation AND w.revision=b.workspace_revision
  AND s.state IN ('active','connected') AND s.ended_at IS NULL
  AND m.revoked_at IS NULL AND w.revoked_at IS NULL AND k.revoked_at IS NULL
FOR SHARE OF a, s, b, w, m, k
