-- Indexed edges only. Storage-job documents are outside the structural index;
-- `job_edges.sql` matches them through their own token indexes.
-- Each key is one probe of the reference layout that `epic_refs_to` selects (CL-782).
WITH edges AS (
    SELECT e.source_id, e.source_project_id AS project, e.target
      FROM unnest($1::text[]) AS keys(key)
      CROSS JOIN LATERAL checklist.epic_refs_to_values(keys.key) e
     WHERE e.source_kind='record'
    UNION
    SELECT e.source_id, e.source_project_id AS project, e.target
      FROM unnest($1::text[]) AS keys(key)
      CROSS JOIN LATERAL (
          SELECT d.target::text AS key
          FROM checklist.epic_ref_targets d
          WHERE d.target = keys.key
            AND EXISTS (SELECT 1 FROM checklist.epic_ref_shape_keys h WHERE h.target = d.id)
          LIMIT 1
      ) sk
      CROSS JOIN LATERAL checklist.epic_refs_to_keys_if_any(sk.key) e
     WHERE e.source_kind='record'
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
