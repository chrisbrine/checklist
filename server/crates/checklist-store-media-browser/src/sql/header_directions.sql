-- Batched directions for MediaRoundHeader in exact source_ids order, 51 from cursor position.
WITH visible AS MATERIALIZED (
    SELECT req.pos::bigint AS pos,
           c.id::text AS id,
           COALESCE(
               c.details->>'created_at',
               to_char(c.authored_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
           ) AS created_at,
           COALESCE(checklist.retention_receipt_payload(c.payload_id), c.details::jsonb) AS body
    FROM unnest($2::text[]) WITH ORDINALITY AS req(id, pos)
    JOIN checklist.media_records c
      ON (c.project_id, c.id, c.family) = ($1, req.id, 'media_review_context')
), total AS (
    SELECT count(*)::bigint AS total_visible FROM visible
), paged AS (
    SELECT pos, id, created_at, body
    FROM visible
    WHERE pos > $3
    ORDER BY pos ASC
    LIMIT 51
)
SELECT COALESCE(p.pos, 0::bigint) AS pos,
       tot.total_visible,
       p.id,
       p.created_at,
       p.body
FROM total tot
LEFT JOIN paged p ON true
ORDER BY p.pos ASC NULLS LAST
