-- Every retained job. `to_jsonb` covers each column, including ones added later.
WITH retained_jobs AS NOT MATERIALIZED (
    SELECT id,project_id,to_jsonb(j) AS doc
    FROM checklist.storage_jobs j
    WHERE kind NOT IN ('ticket_object_delete','ticket_cleanup_pass')
),
