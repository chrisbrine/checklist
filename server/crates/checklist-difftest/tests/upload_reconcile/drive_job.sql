-- The unleased job of a running upload commit drive, stamped when the drive started.
INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
VALUES (gen_random_uuid(),'operation',$1::text,$2,$1::text,'ready',clock_timestamp()-$3::interval)
