-- All source captures and source executions for one ticket, including runs without a submission (CL-921).
-- $1 project_id, $2 task_id, $3 limit+1, $4 offset.
WITH ticket_manifests AS MATERIALIZED (
    SELECT m.id::text AS id,
           m.details->'evidence'->'source_capture'->>'capture_id' AS capture_id,
           m.details->'evidence'->'source_capture'->>'archive_attachment_id' AS archive_att_id
    FROM checklist.manifests m
    WHERE m.project_id = $1 AND m.task_id = $2
),
runs AS (
    SELECT w.id::text AS id,
           w.project_id::text AS project_id,
           w.task_id::text AS task_id,
           w.family AS family,
           w.revision::bigint AS revision,
           w.state AS state,
           w.created_at AS sort_at,
           CASE WHEN w.created_at IS NOT NULL
                THEN to_char(w.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS created_at,
           (
               SELECT tm.id FROM ticket_manifests tm
               WHERE tm.capture_id = w.id
                  OR tm.archive_att_id = w.id
                  OR tm.archive_att_id = w.details->>'archive_attachment_id'
               ORDER BY tm.id DESC
               LIMIT 1
           ) AS submission_id,
           w.details AS details
    FROM checklist.workflow_records w
    WHERE w.project_id = $1 AND w.family = 'source_capture' AND w.task_id = $2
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
           (
               SELECT tm.id FROM ticket_manifests tm
               WHERE tm.id = COALESCE(w.details->>'manifest_id', w.details->>'submission_id')
               LIMIT 1
           ) AS submission_id,
           w.details AS details
    FROM checklist.workflow_records w
    WHERE w.project_id = $1 AND w.family = 'source_execution' AND w.task_id = $2
)
SELECT id, project_id, task_id, family, revision, state, created_at, submission_id, details
FROM runs
ORDER BY sort_at DESC NULLS LAST, id DESC
LIMIT $3 OFFSET $4
