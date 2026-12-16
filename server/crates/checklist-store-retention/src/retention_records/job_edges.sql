-- Storage-job headers and their normalized items are outside the structural
-- index, so every string and object key in them is a token. Each table has a
-- token index (`checklist.reference_tokens`, migration 070221). Its probe finds
-- the retained documents that can hold a target, and the walk below keeps the
-- exact matches. The match reads current rows only, so it runs under the
-- corpus fence: every writer of both tables takes that fence first
-- (`retention_proof_lock`).
--
-- The keys reach the probes through `keys`, so the planner does not fold them
-- into a constant. A folded list of a few hundred keys gets an estimate of
-- nearly every row, and the planner then tokenized every header and item
-- instead of probing the indexes (CL-698). Unfolded, the probes get the same
-- estimate for any number of targets.
WITH keys AS MATERIALIZED (
    SELECT checklist.reference_token_keys($1::text[]) AS keys
), documents AS (
    SELECT j.id,j.project_id,checklist.storage_job_document(j) AS doc
      FROM checklist.storage_jobs j
     WHERE j.kind NOT IN ('ticket_object_delete','ticket_cleanup_pass')
       AND checklist.reference_tokens(checklist.storage_job_document(j))
           && (SELECT keys FROM keys)
    UNION ALL
    SELECT j.id,j.project_id,i.descriptor::jsonb
      FROM checklist.storage_job_items i
      -- One primary-key probe per candidate item. OFFSET 0 keeps the probe
      -- per item: a generic plan cannot estimate the token probe and would
      -- otherwise read every retained header to join a few candidates.
      CROSS JOIN LATERAL (
          SELECT id,project_id FROM checklist.storage_jobs
           WHERE id=i.job_id AND kind NOT IN ('ticket_object_delete','ticket_cleanup_pass')
          OFFSET 0
      ) j
      -- Only items of retained jobs are in the token index (migration 070223).
     WHERE i.reference_match
       AND checklist.reference_tokens(i.descriptor) && (SELECT keys FROM keys)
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
SELECT checklist.epic_reference_source_id('storage_jobs','record',jsonb_build_object('id',job_id))::text AS source_id,
       project,target
FROM hits LIMIT $2
