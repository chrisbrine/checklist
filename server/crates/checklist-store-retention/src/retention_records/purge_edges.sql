-- Indexed edges only. Storage-job documents are outside the structural index;
-- `job_edges.sql` scans them, outside the corpus fence where it can.
WITH edges AS (
    SELECT e.source_id::text, e.source_project_id::text AS project, e.target::text
      FROM checklist.epic_incoming_refs e WHERE e.source_kind='record' AND e.target=ANY($1)
    UNION
    -- Keep an archive descriptor page and the job that owns it together.
    SELECT checklist.epic_reference_source_id('storage_jobs','record',jsonb_build_object('id',p.job_id))::text,
           p.project_id::text,p.page_id::text
    FROM checklist.storage_job_descriptor_pages p
    WHERE p.page_id=ANY($1)
    UNION
    SELECT checklist.epic_reference_source_id('storage_job_descriptor_pages','record',jsonb_build_object('id',p.page_id))::text,
           p.project_id::text,p.job_id::text
    FROM checklist.storage_job_descriptor_pages p
    WHERE p.job_id=ANY($1)
)
SELECT source_id,project,target FROM edges LIMIT $2
