-- Lock order matches revoke_issuer, replace_machine_grants, and lock_refresh:
-- caller issuer -> broker/session -> machine issuer/scopes -> agent grant -> token family.
-- auth_tokens is never locked ahead of identity_token_families and is rechecked after f is locked.
SELECT t.issuer_id::text AS issuer_id, t.family_id,
       i.principal::text AS principal, i.generation::bigint AS generation,
       t.verifier::bytea AS verifier, t.verifier_version
FROM checklist.auth_tokens t
JOIN checklist.issuer_bindings i
  ON i.id = t.issuer_id AND i.kind = $2 AND i.generation = t.issuer_generation
 AND i.revoked_at IS NULL
JOIN checklist.identity_broker_sessions b ON b.session_id = t.issuer_id
JOIN checklist.sessions s
  ON s.id = b.session_id AND s.machine_id IS NOT NULL
 AND s.authorization_generation = i.generation
 AND s.state = 'active' AND s.ended_at IS NULL
JOIN checklist.issuer_bindings m_i
  ON m_i.id = s.machine_id AND m_i.kind = 'machine'
 AND m_i.generation = b.machine_generation AND m_i.revoked_at IS NULL
JOIN checklist.identity_machines m
  ON m.issuer_id = s.machine_id
 AND jsonb_typeof(m.providers) = 'array'
 AND m.providers ? (b.attestation->>'provider')
JOIN checklist.workspace_grants w
  ON w.machine_id = m.issuer_id
 AND w.id = (b.attestation->>'workspace_id')
 AND w.root_ref = (b.attestation->>'root_ref')
 AND encode(w.root_fingerprint, 'hex') = (b.attestation->>'root_fingerprint')
 AND w.binding_scope = (b.attestation->>'binding_scope')
 AND w.revision = b.workspace_revision AND w.revoked_at IS NULL
JOIN checklist.identity_workspace_capabilities a ON a.workspace_id = w.id
JOIN checklist.project_grants mg
  ON mg.project_id = w.project_id AND mg.issuer_id = m.issuer_id
 AND mg.generation = b.machine_grant_generation AND mg.revoked_at IS NULL
 AND (mg.workspace_id IS NULL OR mg.workspace_id = w.id)
JOIN checklist.project_grants pg
  ON pg.project_id = w.project_id AND pg.issuer_id = t.issuer_id
 AND pg.workspace_id = w.id AND pg.revoked_at IS NULL
JOIN checklist.identity_token_families f
  ON f.id = t.family_id AND f.issuer_id = t.issuer_id
 AND f.incarnation = $5 AND f.authority_epoch = $6 AND f.revoked_at IS NULL
WHERE t.id = $1 AND t.audience = $3 AND t.kind = $4
FOR SHARE OF i, b, s, m_i, m, w, a, mg, pg, f
