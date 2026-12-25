-- Statement 5 of MediaExamples: all candidates and current published targets by ID.
SELECT 'candidate'::text AS kind,
       c.id::text AS id,
       COALESCE(checklist.retention_receipt_payload(c.payload_id), c.details::jsonb)
           || jsonb_strip_nulls(jsonb_build_object(
               'id', c.id, 'round_id', c.round_id, 'item_id', c.item_id, 'revision', c.revision
           )) AS body
FROM unnest($2::text[]) AS req(id)
JOIN checklist.media_records c
  ON (c.project_id, c.id, c.family) = ($1, req.id, 'media_candidate')
UNION ALL
SELECT 'target'::text AS kind,
       t.id::text AS id,
       COALESCE(checklist.retention_receipt_payload(t.payload_id), t.details::jsonb)
           || jsonb_strip_nulls(jsonb_build_object(
               'id', t.id, 'round_id', t.round_id, 'item_id', t.item_id, 'revision', t.revision
           )) AS body
FROM unnest($3::text[]) AS req(id)
JOIN checklist.media_records t
  ON (t.project_id, t.id, t.family) = ($1, req.id, 'media_item_target')
