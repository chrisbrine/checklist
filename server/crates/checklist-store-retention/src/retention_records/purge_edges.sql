WITH targets(target) AS MATERIALIZED (
    SELECT DISTINCT val COLLATE "C" AS target
    FROM unnest($1::text[]) AS val
), target_flags AS MATERIALIZED (
    SELECT EXISTS(SELECT 1 FROM targets) AS has_targets,
           EXISTS(SELECT 1 FROM targets WHERE target ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}T') AS has_timestamps
), retained_jobs AS MATERIALIZED (
    SELECT j.id, j.project_id, j.task_id, j.cause, j.media_round_id,
           j.descriptor_page_generation, j.round_family, j.kind, j.state,
           j.parent_principal, j.parent_command_id, j.last_error_code,
           j.created_at, j.updated_at, j.completed_at,
           j.details::jsonb AS details, j.summary::jsonb AS summary
    FROM checklist.storage_jobs j
    WHERE (SELECT has_targets FROM target_flags)
      AND j.kind NOT IN ('ticket_object_delete','ticket_cleanup_pass')
), column_name_hits AS (
    SELECT t.target
    FROM targets t
    WHERE t.target = ANY(ARRAY[
        'id','project_id','task_id','cause','media_round_id',
        'descriptor_page_generation','storage_order','round_family',
        'revision','kind','state','parent_principal','parent_command_id',
        'created_at','updated_at','completed_at','selected_bytes',
        'retained_bytes','cleared_bytes','details','item_count',
        'processed_count','last_error_code','summary',
        'legacy_backup_seen_rowid','last_backup_proof_order',
        'legacy_copy_retry_consumed'
    ]::text[])
), scalar_hits AS (
    SELECT j.id, j.project_id, t.target
    FROM retained_jobs j
    CROSS JOIN LATERAL (
        VALUES (j.id::text), (j.project_id::text), (j.task_id::text),
               (j.cause), (j.media_round_id::text), (j.descriptor_page_generation::text),
               (j.round_family), (j.kind), (j.state),
               (j.parent_principal::text), (j.parent_command_id::text),
               (j.last_error_code)
    ) AS v(val)
    JOIN targets t ON t.target = v.val COLLATE "C"
    WHERE v.val IS NOT NULL
), timestamp_hits AS (
    SELECT j.id, j.project_id, t.target
    FROM retained_jobs j
    CROSS JOIN LATERAL (
        VALUES (to_jsonb(j.created_at) #>> '{}'),
               (to_jsonb(j.updated_at) #>> '{}'),
               (to_jsonb(j.completed_at) #>> '{}')
    ) AS v(val)
    JOIN targets t ON t.target = v.val COLLATE "C"
    WHERE (SELECT has_timestamps FROM target_flags) AND v.val IS NOT NULL
), json_docs AS (
    SELECT j.id, j.project_id, j.details AS doc
    FROM retained_jobs j
    WHERE j.details <> '{}'::jsonb AND j.details <> '[]'::jsonb
    UNION ALL
    SELECT j.id, j.project_id, j.summary AS doc
    FROM retained_jobs j
    WHERE j.summary <> '{}'::jsonb AND j.summary <> '[]'::jsonb
    UNION ALL
    SELECT j.id, j.project_id, i.descriptor::jsonb AS doc
    FROM retained_jobs j
    JOIN checklist.storage_job_items i ON i.job_id = j.id
    WHERE i.descriptor <> '{}'::jsonb AND i.descriptor <> '[]'::jsonb
), json_tokens AS (
    SELECT d.id, d.project_id, t.target
    FROM json_docs d
    CROSS JOIN LATERAL (
        SELECT token
        FROM jsonb_path_query(d.doc, 'strict $.** ? (@.type() == "string" || @.type() == "object")') AS tree(token)
        WHERE jsonb_typeof(token) = 'string'
           OR CASE WHEN cardinality($1) <= 16 THEN token ?| $1 ELSE true END
    ) node
    CROSS JOIN LATERAL (
        SELECT key COLLATE "C" AS target
        FROM jsonb_object_keys(CASE jsonb_typeof(node.token) WHEN 'object' THEN node.token ELSE '{}'::jsonb END) AS key
        UNION ALL
        SELECT (node.token #>> '{}') COLLATE "C"
        WHERE jsonb_typeof(node.token) = 'string'
    ) tok
    JOIN targets t ON t.target = tok.target
), job_hits AS (
    SELECT j.id, j.project_id, c.target
    FROM retained_jobs j CROSS JOIN column_name_hits c
    UNION
    SELECT id, project_id, target FROM scalar_hits
    UNION
    SELECT id, project_id, target FROM timestamp_hits
    UNION
    SELECT id, project_id, target FROM json_tokens
), edges AS (
    SELECT e.source_id::text, e.source_project_id::text AS project, e.target::text
      FROM checklist.epic_incoming_refs e WHERE e.source_kind='record' AND e.target=ANY($1)
    UNION
    -- Job headers and their normalized items are outside the structural index.
    SELECT checklist.epic_reference_source_id('storage_jobs','record',jsonb_build_object('id',h.id))::text,
           h.project_id::text, h.target
      FROM job_hits h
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
