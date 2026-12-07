SELECT i.principal::text,k.public_key FROM checklist.issuer_bindings i
JOIN checklist.issuer_keys k ON k.issuer_id=i.id AND k.generation=i.generation
WHERE i.id=$1 AND i.generation=$2 AND i.kind='owner_device' AND i.revoked_at IS NULL
  AND k.purpose='owner_signing' AND k.revoked_at IS NULL
FOR SHARE OF i,k
