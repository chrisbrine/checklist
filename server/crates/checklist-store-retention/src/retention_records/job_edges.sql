-- Follows a `retained_jobs(id,project_id,doc)` head: `jobs_all.sql` or
-- `jobs_since.sql`. Job headers and their normalized items are outside the
-- structural index, so every string and object key in them is a token.
documents AS (
    SELECT id,project_id,doc FROM retained_jobs
    UNION ALL
    SELECT j.id,j.project_id,i.descriptor::jsonb
    FROM retained_jobs j JOIN checklist.storage_job_items i ON i.job_id=j.id
), hits AS (
    SELECT DISTINCT j.id::text AS job_id,j.project_id::text AS project,t.target
      FROM documents j
      CROSS JOIN LATERAL (
          SELECT token
            FROM jsonb_path_query(j.doc, 'strict $.**') AS tree(token)
           WHERE CASE jsonb_typeof(token)
               -- For wide target sets, expand the object once and filter the
               -- emitted keys below instead of probing every target per object.
               WHEN 'object' THEN CASE WHEN cardinality($1) <= 16 THEN token ?| $1 ELSE true END
               WHEN 'string' THEN (token #>> '{}') COLLATE "C"=ANY($1)
               ELSE false END
      ) matched
      CROSS JOIN LATERAL (
          SELECT key AS target
            FROM jsonb_object_keys(CASE jsonb_typeof(token)
                WHEN 'object' THEN token ELSE '{}'::jsonb END) key
          UNION ALL
          SELECT token #>> '{}' WHERE jsonb_typeof(token) = 'string'
      ) t
      WHERE t.target COLLATE "C"=ANY($1)
)
SELECT job_id,
       checklist.epic_reference_source_id('storage_jobs','record',jsonb_build_object('id',job_id))::text AS source_id,
       project,target
FROM hits LIMIT $2
