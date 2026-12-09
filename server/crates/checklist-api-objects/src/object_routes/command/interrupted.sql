SELECT u.id, o.id, o.object_series_id, o.bucket, u.staging_key, o.object_key,
       to_json(u.expires_at)#>>'{}', u.ticket_revision::bigint
FROM checklist.objects o
JOIN checklist.uploads u ON o.id=u.object_id
WHERE o.project_id=$1 AND o.ticket_id=$2 AND o.kind='source_capture'
  AND o.display_name=$3 AND o.size=$4 AND o.sha256=$5
  AND o.object_version=1 AND o.state='reserved' AND o.bucket_role='managed' AND o.provider_version IS NULL
  AND u.issuer_id=$6 AND u.principal=$7 AND u.issuer_generation=$8
  AND u.grant_generation=$9 AND u.authority_epoch=$10 AND u.incarnation=$11
  AND u.capability=$12 AND ($13::uuid IS NULL OR u.id=$13)
  AND u.state='reserved' AND u.expires_at>clock_timestamp()
  AND u.previous_object_id IS NULL AND u.commit_command_id IS NULL AND u.staging_version IS NULL
  AND EXISTS (
      SELECT FROM checklist.transfer_grants g
      JOIN checklist.transfer_admissions a ON a.grant_id=g.id
      WHERE g.upload_id=u.id
  )
  AND NOT EXISTS (
      SELECT FROM checklist.transfer_grants g
      JOIN checklist.transfer_admissions a ON a.grant_id=g.id
      WHERE g.upload_id=u.id AND a.finished_at IS NULL AND a.deadline>clock_timestamp()
  )
  AND NOT EXISTS (
      SELECT FROM checklist.operations op WHERE op.project_id=o.project_id
        AND op.method IN ('upload_commit','attachment_add')
        AND op.state IN ('queued','running') AND op.intent->>'upload_id'=u.id::text
  )
ORDER BY u.expires_at DESC, u.id DESC
LIMIT 1
