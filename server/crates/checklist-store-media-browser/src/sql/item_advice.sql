-- Statement 3 of MediaItemRead: newest 100 suggestions for the item.
SELECT s.id::text AS id,
       COALESCE(
           s.details->>'created_at',
           to_char(s.authored_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
       ) AS created_at,
       COALESCE(checklist.retention_receipt_payload(s.payload_id), s.details::jsonb) AS body
FROM checklist.media_records s
WHERE s.project_id = $1 AND s.family = 'media_suggestion'
  AND s.round_id = $2 AND s.item_id = $3
ORDER BY s.storage_order DESC
LIMIT 100
