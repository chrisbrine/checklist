SELECT 'baseline'::text AS kind,
       d.item_id::text AS item_id,
       t.id::text AS task_id,
       NULL::text AS basis,
       COALESCE(checklist.retention_receipt_payload(d.payload_id), d.details::jsonb) AS decision_body
FROM sent_req s
JOIN checklist.media_records d
  ON (d.project_id, d.id, d.family) = ($1, s.decision_id, 'media_owner_decision')
LEFT JOIN checklist.tickets t
  ON $5 AND (t.project_id, t.id) = ($1, s.task_id)
 AND NOT t.trashed AND NOT t.purged
WHERE d.round_id = $2
UNION ALL
SELECT 'member'::text AS kind,
       i.id::text AS item_id,
       t.id::text AS task_id,
       mem.review_basis_signature AS basis,
       COALESCE(checklist.retention_receipt_payload(d.payload_id), d.details::jsonb) AS decision_body
FROM members mem
JOIN checklist.media_records i
  ON (i.project_id, i.id, i.family) = ($1, mem.item_id, 'media_item')
 AND i.round_id = $2
JOIN checklist.media_records d
  ON (d.project_id, d.id, d.family) = ($1, i.details->>'last_decision_id', 'media_owner_decision')
 AND d.item_id = i.id
LEFT JOIN checklist.tickets t
  ON $5 AND (t.project_id, t.id) = ($1, COALESCE(i.task_id, i.details->>'task_id'))
 AND NOT t.trashed AND NOT t.purged
