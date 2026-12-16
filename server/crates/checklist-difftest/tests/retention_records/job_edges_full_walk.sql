-- The documents of the storage-job match before CL-696 (origin/main 0abb423d
-- jobs_all.sql and job_edges.sql): every retained header, as `to_jsonb` in the
-- session (UTC in every store transaction), and every item of a retained job.
-- Tests append the unchanged `hits` walk of job_edges.sql, so this oracle walks
-- every retained document where the indexed match walks only its candidates.
WITH documents AS (
    SELECT id,project_id,to_jsonb(j) AS doc
    FROM checklist.storage_jobs j
    WHERE kind NOT IN ('ticket_object_delete','ticket_cleanup_pass')
    UNION ALL
    SELECT j.id,j.project_id,i.descriptor::jsonb
    FROM checklist.storage_jobs j JOIN checklist.storage_job_items i ON i.job_id=j.id
    WHERE j.kind NOT IN ('ticket_object_delete','ticket_cleanup_pass')
)
