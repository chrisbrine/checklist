SELECT u.id, o.bucket, u.staging_key
FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
WHERE o.project_id=$1 AND ($3::uuid[] IS NULL OR u.id=ANY($3))
  AND u.issuer_id IS NOT NULL AND u.capability<>'review_evidence_add'
  AND o.bucket_role='managed' AND o.state='reserved' AND o.provider_version IS NULL
  AND u.state='reserved' AND u.commit_command_id IS NULL AND u.staging_version IS NULL
  AND u.expires_at>clock_timestamp()
  AND o.created_at <= $2::timestamptz - make_interval(secs => $4)
  AND NOT EXISTS (
      SELECT FROM checklist.transfer_grants g
      LEFT JOIN checklist.transfer_admissions a ON a.grant_id=g.id
      WHERE g.upload_id=u.id AND (g.expires_at>$2 OR
          (a.id IS NOT NULL AND (a.finished_at IS NULL OR a.finished_at>$2 - interval '1 hour')))
  )
  AND NOT EXISTS (
      SELECT FROM checklist.operations op WHERE op.project_id=o.project_id
        AND op.method IN ('upload_commit','attachment_add')
        AND op.state IN ('queued','running') AND op.intent->>'upload_id'=u.id::text
  )
