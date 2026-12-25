-- Linked ticket fingerprint for MediaRoundHeader (covers round link + every receipt destination).
WITH round_row AS MATERIALIZED (
    SELECT r.task_id,
           COALESCE(checklist.retention_receipt_payload(r.payload_id), r.details::jsonb) AS body
    FROM checklist.media_records r
    WHERE r.project_id = $1 AND r.id = $2 AND r.family = 'media_round'
), linked AS (
    SELECT task_id FROM round_row WHERE task_id IS NOT NULL
    UNION
    SELECT s->>'task_id' AS task_id
    FROM round_row
    CROSS JOIN LATERAL jsonb_array_elements(
        CASE WHEN jsonb_typeof(body->'last_result_sent'->'sends') = 'array'
             THEN body->'last_result_sent'->'sends' ELSE '[]'::jsonb END
    ) AS s
    WHERE s->>'task_id' IS NOT NULL
)
SELECT p.taxonomy_revision::text,
       COALESCE((
           SELECT jsonb_agg(jsonb_build_array(t.id, t.revision, t.trashed, t.purged) ORDER BY t.id)
           FROM linked
           JOIN checklist.tickets t ON (t.project_id, t.id) = ($1, linked.task_id)
       ), '[]'::jsonb)
FROM checklist.projects p
WHERE p.id = $1
