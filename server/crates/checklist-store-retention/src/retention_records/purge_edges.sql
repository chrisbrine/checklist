WITH retained_jobs AS NOT MATERIALIZED (
    SELECT id,project_id,to_jsonb(j) AS doc
    FROM checklist.storage_jobs j
    WHERE kind NOT IN ('ticket_object_delete','ticket_cleanup_pass')
), documents AS (
    SELECT id,project_id,doc FROM retained_jobs
    UNION ALL
    SELECT j.id,j.project_id,i.descriptor::jsonb
    FROM retained_jobs j JOIN checklist.storage_job_items i ON i.job_id=j.id
), edges AS (
    SELECT e.source_id::text, e.source_project_id::text AS project, e.target::text
      FROM checklist.epic_incoming_refs e WHERE e.source_kind='record' AND e.target=ANY($1)
    UNION
    -- Job headers and their normalized items are outside the structural index.
    SELECT checklist.epic_reference_source_id('storage_jobs','record',jsonb_build_object('id',j.id))::text,
           j.project_id::text,t.target
      FROM documents j
      CROSS JOIN LATERAL (
          SELECT CASE jsonb_typeof(value) WHEN 'object' THEN key ELSE value #>> '{}' END AS target
            FROM jsonb_path_query(j.doc, 'strict $.**') AS tree(value)
            LEFT JOIN LATERAL jsonb_object_keys(
                CASE jsonb_typeof(value) WHEN 'object' THEN value ELSE '{}'::jsonb END
            ) key ON true
           WHERE jsonb_typeof(value) IN ('object','string')
      ) t
      WHERE t.target COLLATE "C"=ANY($1)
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
