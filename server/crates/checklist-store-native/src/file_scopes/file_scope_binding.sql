SELECT i.server_id, i.incarnation, clock_timestamp() AS now,
       m.id::text AS machine, m.generation::bigint AS machine_generation,
       w.revision::bigint AS workspace_revision, k.public_key AS key
FROM checklist.sessions s
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
JOIN checklist.workspace_grants w ON w.id=b.workspace_id AND w.machine_id=s.machine_id
JOIN checklist.issuer_bindings m ON m.id=s.machine_id AND m.kind='machine'
JOIN checklist.issuer_keys k ON k.issuer_id=m.id AND k.generation=m.generation
    AND k.purpose='machine_attestation'
CROSS JOIN checklist.installation i
WHERE s.id=$1 AND s.authorization_generation=$2 AND w.project_id=$3
  AND w.id=$4 AND w.root_fingerprint=$5 AND w.permission='write'
  AND m.generation=b.machine_generation AND w.revision=b.workspace_revision
  AND s.state IN ('active','connected') AND s.ended_at IS NULL
  AND m.revoked_at IS NULL AND w.revoked_at IS NULL AND k.revoked_at IS NULL
  AND ((w.binding_scope='codex_container' AND s.provider='codex')
    OR (w.binding_scope='claude_container' AND s.provider='claude')
    OR (w.binding_scope='gemini_container' AND s.provider='gemini'))
