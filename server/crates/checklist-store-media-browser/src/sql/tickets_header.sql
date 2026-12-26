-- Linked ticket fingerprint for MediaRoundHeader (visible round link + item links + receipt destinations).
WITH round_row AS MATERIALIZED (
    SELECT r.task_id,
           COALESCE(checklist.retention_receipt_payload(r.payload_id), r.details::jsonb) AS body
    FROM checklist.media_records r
    WHERE r.project_id = $1 AND r.id = $2 AND r.family = 'media_round'
), linked AS (
    SELECT COALESCE(task_id, body->>'task_id') AS task_id
    FROM round_row
    WHERE COALESCE(task_id, body->>'task_id') IS NOT NULL
    UNION
    SELECT s->>'task_id' AS task_id
    FROM round_row
    CROSS JOIN LATERAL jsonb_array_elements(
        CASE WHEN jsonb_typeof(body->'last_result_sent'->'sends') = 'array'
             THEN body->'last_result_sent'->'sends' ELSE '[]'::jsonb END
    ) AS s
    WHERE s->>'task_id' IS NOT NULL
    UNION
    SELECT COALESCE(i.task_id, i.details->>'task_id') AS task_id
    FROM checklist.media_records i
    WHERE i.project_id = $1 AND i.round_id = $2 AND i.family = 'media_item'
      AND COALESCE(i.state, '') NOT IN ('deleted', 'deleting', 'tombstone')
      AND COALESCE(i.task_id, i.details->>'task_id') IS NOT NULL
)
SELECT p.taxonomy_revision::text,
       COALESCE((
           SELECT jsonb_agg(jsonb_build_array(t.id, t.revision) ORDER BY t.id)
           FROM linked
           JOIN checklist.tickets t ON (t.project_id, t.id) = ($1, linked.task_id)
           WHERE NOT t.trashed AND NOT t.purged
       ), '[]'::jsonb)
FROM checklist.projects p
WHERE p.id = $1
