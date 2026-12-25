), members AS MATERIALIZED (
    SELECT entry.item_id, entry.review_basis_signature
    FROM manifest_root m
    CROSS JOIN LATERAL jsonb_to_recordset(
        CASE WHEN jsonb_typeof(m.details->'items') = 'array' THEN m.details->'items' END
    ) AS entry(item_id text, review_basis_signature text)
    UNION ALL
    SELECT entry.item_id, entry.review_basis_signature
    FROM manifest_root m
    CROSS JOIN LATERAL (
        SELECT checklist.retention_receipt_payload(m.payload_id) AS body
    ) det
    CROSS JOIN LATERAL jsonb_to_recordset(
        CASE WHEN m.payload_id IS NOT NULL AND NOT (m.details ? 'page_count')
                  AND jsonb_typeof(det.body->'items') = 'array'
             THEN det.body->'items' END
    ) AS entry(item_id text, review_basis_signature text)
    UNION ALL
    SELECT entry.item_id, entry.review_basis_signature
    FROM manifest_root m
    JOIN checklist.media_records page
      ON page.project_id = $1 AND page.round_id = $2
     AND page.family = 'media_round_manifest_page' AND page.details->>'manifest_id' = m.id
    CROSS JOIN LATERAL jsonb_to_recordset(page.details->'items')
        AS entry(item_id text, review_basis_signature text)
)
