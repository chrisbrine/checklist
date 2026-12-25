-- Statement 6 of MediaExamples: recursive predecessor items and kept targets with cycle guard.
WITH RECURSIVE walk(item_id, target_id, visited) AS (
    SELECT s.item_id, s.target_id, ARRAY[s.item_id]::text[]
    FROM unnest($2::text[], $3::text[]) AS s(item_id, target_id)
    UNION ALL
    SELECT next_item.body->>'predecessor_item_id',
           next_item.body->>'predecessor_target_id',
           w.visited || (next_item.body->>'predecessor_item_id')
    FROM walk w
    JOIN LATERAL (
        SELECT COALESCE(checklist.retention_receipt_payload(i.payload_id), i.details::jsonb) AS body
        FROM checklist.media_records i
        WHERE (i.project_id, i.id, i.family) = ($1, w.item_id, 'media_item')
    ) next_item ON true
    WHERE next_item.body->>'predecessor_item_id' IS NOT NULL
      AND next_item.body->>'predecessor_target_id' IS NOT NULL
      AND NOT ((next_item.body->>'predecessor_item_id') = ANY(w.visited))
      AND array_length(w.visited, 1) < 64
)
SELECT DISTINCT 'item'::text AS kind,
       i.id::text AS id,
       COALESCE(checklist.retention_receipt_payload(i.payload_id), i.details::jsonb)
           || jsonb_strip_nulls(jsonb_build_object(
               'id', i.id, 'round_id', i.round_id, 'revision', i.revision
           )) AS body
FROM walk w
JOIN checklist.media_records i
  ON (i.project_id, i.id, i.family) = ($1, w.item_id, 'media_item')
UNION ALL
SELECT DISTINCT 'target'::text AS kind,
       t.id::text AS id,
       COALESCE(checklist.retention_receipt_payload(t.payload_id), t.details::jsonb)
           || jsonb_strip_nulls(jsonb_build_object(
               'id', t.id, 'round_id', t.round_id, 'item_id', t.item_id, 'revision', t.revision
           )) AS body
FROM walk w
JOIN checklist.media_records t
  ON (t.project_id, t.id, t.family) = ($1, w.target_id, 'media_item_target')
