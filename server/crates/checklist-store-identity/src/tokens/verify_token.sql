-- Non-agent access/refresh token verification with exact issuer -> family lock order.
SELECT t.issuer_id::text AS issuer_id, t.family_id,
       i.principal::text AS principal, i.generation::bigint AS generation,
       t.verifier::bytea AS verifier, t.verifier_version
FROM checklist.auth_tokens t
JOIN checklist.issuer_bindings i
  ON i.id = t.issuer_id AND i.kind = $2 AND i.generation = t.issuer_generation
 AND i.revoked_at IS NULL
JOIN checklist.identity_token_families f
  ON f.id = t.family_id AND f.issuer_id = t.issuer_id
 AND f.incarnation = $5 AND f.authority_epoch = $6 AND f.revoked_at IS NULL
WHERE t.id = $1 AND t.audience = $3 AND t.kind = $4
FOR SHARE OF i, f
