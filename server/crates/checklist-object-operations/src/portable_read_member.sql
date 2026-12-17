SELECT o.bucket,o.object_key,o.size::bigint,o.sha256::bytea,o.object_version::bigint,
       e.scope_digest::bytea
FROM checklist.portable_exports e JOIN checklist.objects m ON m.id=e.manifest_object
JOIN checklist.portable_export_items i ON i.export_id=e.id
JOIN checklist.objects o ON o.id=i.object_id
WHERE e.id=$1 AND e.project_id=$2 AND e.issuer_id=$3 AND e.issuer_generation=$4
  AND e.grant_generation=$5 AND e.incarnation=$6 AND e.principal=$7 AND e.revoked_at IS NULL
  AND e.manifest_digest=$8 AND m.sha256=$8 AND m.state='available' AND m.provider_version IS NULL
  AND m.kind='export' AND m.bucket=o.bucket AND m.object_key='portable/'||e.id::text||'/'||m.id::text
  AND o.id=$9 AND o.state='available' AND o.provider_version IS NULL
  AND o.kind='export' AND o.bucket_role='portable_export'
  AND o.object_key='portable/'||e.id::text||'/'||o.id::text
FOR SHARE OF e,m,i,o
