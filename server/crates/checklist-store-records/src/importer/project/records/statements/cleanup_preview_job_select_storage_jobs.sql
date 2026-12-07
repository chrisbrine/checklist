SELECT j.id::text FROM checklist.storage_jobs j
CROSS JOIN LATERAL (SELECT COALESCE(
   (SELECT convert_from(string_agg(p.data,''::bytea ORDER BY p.ordinal),'UTF8')::jsonb
    FROM checklist.payload_parts p WHERE p.payload_id=j.legacy_payload_id),
   j.details) AS d) source
WHERE j.project_id=$1 AND j.task_id=$2 AND j.kind='archive_cleanup'
  AND source.d->>'preview_id'=$3 AND source.d->>'plan_sha256'=$4
  AND source.d->>'task_revision'=$5 AND source.d->>'settings_revision'=$6
LIMIT 2
