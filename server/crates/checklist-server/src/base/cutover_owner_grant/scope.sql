SELECT project.archived
FROM checklist.identity_owner_state state
JOIN checklist.issuer_bindings owner ON owner.principal=state.principal
JOIN checklist.issuer_keys signing_key ON signing_key.issuer_id=owner.id
  AND signing_key.generation=owner.generation AND signing_key.public_key=owner.public_key
JOIN checklist.projects project ON project.id=$4 COLLATE "C"
WHERE state.initialized AND state.principal=$1 COLLATE "C"
  AND owner.id=$2 COLLATE "C" AND owner.kind='owner_device'
  AND owner.generation=$3 AND owner.revoked_at IS NULL
  AND signing_key.purpose='owner_signing' AND signing_key.revoked_at IS NULL
  AND signing_key.fingerprint=$5 AND sha256(signing_key.public_key)=$5
FOR SHARE OF state, owner, signing_key, project
