INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
SELECT w.worker_id,'retention_bytes',w.job_id,w.project_id,w.job_id,'ready',clock_timestamp()
FROM unnest($1::uuid[],$2::text[],$3::text[]) AS w(worker_id,project_id,job_id)
ON CONFLICT (kind,dedupe_key) DO UPDATE SET
   state='ready',available_at=EXCLUDED.available_at,attempt_count=0,
   last_error_code=NULL,lease_owner=NULL,lease_until=NULL
WHERE worker_jobs.state IN ('complete','failed','suspended')
