-- Statement 1 of MediaExamples: asked round, item, schema match validation, and shown target metadata.
WITH round_ctx AS MATERIALIZED (
    SELECT r.id, r.project_id, r.type_id,
           COALESCE(checklist.retention_receipt_payload(r.payload_id), r.details::jsonb) AS round_body,
           COALESCE(checklist.retention_receipt_payload(d.payload_id), d.details::jsonb) AS def_body
    FROM checklist.media_records r
    JOIN checklist.media_records d
      ON (d.project_id, d.id, d.family) =
         (r.project_id, r.details->>'type_revision_id', 'media_review_type_revision')
    WHERE r.project_id = $1 AND r.id = $2 AND r.family = 'media_round'
      AND r.state IN ('draft', 'open', 'closed', 'canceled', 'archived')
), manifest_root AS MATERIALIZED (
    SELECT m.id, m.payload_id, m.details
    FROM round_ctx r
    JOIN checklist.media_records m
      ON (m.project_id, m.id, m.family) =
         (r.project_id, r.round_body->>'manifest_id', 'media_round_manifest')
    WHERE m.round_id = r.id
), member AS MATERIALIZED (
    SELECT entry.target_id
    FROM manifest_root m
    CROSS JOIN LATERAL jsonb_to_recordset(
        CASE WHEN jsonb_typeof(m.details->'items') = 'array' THEN m.details->'items' END
    ) AS entry(item_id text, target_id text)
    WHERE entry.item_id = $3
    UNION ALL
    SELECT entry.target_id
    FROM manifest_root m
    CROSS JOIN LATERAL (SELECT checklist.retention_receipt_payload(m.payload_id) AS body) det
    CROSS JOIN LATERAL jsonb_to_recordset(
        CASE WHEN m.payload_id IS NOT NULL AND NOT (m.details ? 'page_count')
                  AND jsonb_typeof(det.body->'items') = 'array'
             THEN det.body->'items' END
    ) AS entry(item_id text, target_id text)
    WHERE entry.item_id = $3
    UNION ALL
    SELECT entry.target_id
    FROM manifest_root m
    JOIN checklist.media_records page
      ON page.project_id = $1 AND page.round_id = $2
     AND page.family = 'media_round_manifest_page' AND page.details->>'manifest_id' = m.id
    CROSS JOIN LATERAL jsonb_to_recordset(page.details->'items')
        AS entry(item_id text, target_id text)
    WHERE entry.item_id = $3
)
SELECT r.type_id::text AS type_id,
       NOT EXISTS (
           SELECT 1 FROM unnest($4::text[]) req(fid)
           WHERE NOT EXISTS (
               SELECT 1 FROM jsonb_array_elements(r.def_body->'schema'->'fields') f
               WHERE f->>'id' = req.fid
           )
       ) AS schema_valid,
       COALESCE(
           COALESCE(checklist.retention_receipt_payload(t.payload_id), t.details::jsonb)->'metadata',
           '{}'::jsonb
       ) AS metadata
FROM round_ctx r
JOIN checklist.media_records i
  ON (i.project_id, i.id, i.family) = (r.project_id, $3, 'media_item')
 AND i.round_id = r.id
 AND COALESCE(i.state, '') NOT IN ('deleted', 'deleting', 'tombstone')
LEFT JOIN member m ON true
JOIN checklist.media_records t
  ON (t.project_id, t.id, t.family) =
     (i.project_id, COALESCE(m.target_id, i.details->>'draft_target_id'), 'media_item_target')
 AND t.item_id = i.id
