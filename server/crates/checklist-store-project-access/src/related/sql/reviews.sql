SELECT r.id::text,
       r.task_id::text,
       r.gate,
       r.verdict,
       r.details->>'blocked_on' AS blocked_on,
       r.details->>'reason' AS reason
FROM checklist.reviews r
WHERE r.project_id = $1::text
  AND r.task_id = ANY($2::text[])
ORDER BY r.created_at DESC, r.id DESC
LIMIT 150
