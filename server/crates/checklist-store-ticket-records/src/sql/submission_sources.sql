-- Source captures and executions linked to one submission (CL-921 / CL-864 T8).
-- $1 project_id, $2 task_id, $3 manifest_id, $4 optional capture_id, $5 optional archive_att_id.
WITH runs AS (
    SELECT w.id::text AS id,
           w.project_id::text AS project_id,
           w.task_id::text AS task_id,
           w.family AS family,
           w.revision::bigint AS revision,
           w.state AS state,
           w.created_at AS sort_at,
           CASE WHEN w.created_at IS NOT NULL
                THEN to_char(w.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS created_at,
           $3::text AS submission_id,
           w.details AS details
    FROM checklist.workflow_records w
    WHERE w.project_id = $1 AND w.family = 'source_capture' AND w.task_id = $2
      AND (($4::text IS NOT NULL AND w.id = $4)
           OR ($5::text IS NOT NULL AND (w.id = $5 OR w.details->>'archive_attachment_id' = $5)))
    UNION ALL
    SELECT w.id::text AS id,
           w.project_id::text AS project_id,
           w.task_id::text AS task_id,
           w.family AS family,
           w.revision::bigint AS revision,
           w.state AS state,
           w.created_at AS sort_at,
           CASE WHEN w.created_at IS NOT NULL
                THEN to_char(w.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS created_at,
           $3::text AS submission_id,
           w.details AS details
    FROM checklist.workflow_records w
    WHERE w.project_id = $1 AND w.family = 'source_execution' AND w.task_id = $2
      AND COALESCE(w.details->>'manifest_id', w.details->>'submission_id') = $3
)
SELECT id, project_id, task_id, family, revision, state, created_at, submission_id, details
FROM runs
ORDER BY sort_at DESC NULLS LAST, id DESC
LIMIT 51
