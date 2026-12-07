SELECT w.project_id::text,w.revision::bigint,w.machine_id::text,w.machine_generation::bigint,
       w.machine_grant_generation::bigint,w.root_ref,w.root_fingerprint::bytea,w.label
FROM checklist.owner_workspaces w
JOIN checklist.issuer_bindings m ON m.id=w.machine_id AND m.generation=w.machine_generation
JOIN checklist.project_grants g ON g.project_id=w.project_id AND g.issuer_id=m.id
    AND g.generation=w.machine_grant_generation
JOIN checklist.issuer_keys k ON k.issuer_id=m.id AND k.generation=m.generation
    AND k.purpose='machine_attestation' AND k.revoked_at IS NULL
CROSS JOIN checklist.installation i
WHERE w.project_id=ANY($1::text[]) AND m.kind='machine' AND m.revoked_at IS NULL AND g.revoked_at IS NULL
    AND (w.incarnation,w.authority_epoch)=(i.incarnation,i.authority_epoch)
