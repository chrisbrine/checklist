UPDATE checklist.worker_jobs j SET state='complete',lease_owner=NULL,lease_until=NULL
FROM checklist.operations o
WHERE o.id=ANY($1::text[]::uuid[]) AND o.state IN ('queued','running')
  AND o.method='media_intake_preview'
  AND j.kind='operation' AND j.target_id=o.id::text AND j.state IN ('ready','leased')
