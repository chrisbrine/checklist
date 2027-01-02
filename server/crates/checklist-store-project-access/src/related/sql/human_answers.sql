SELECT rr.id::text AS response_id,
       hr.id::text AS request_id,
       hr.task_id::text,
       rr.origin,
       to_char(rr.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS created_at,
       COALESCE(hr.form->>'title', hr.details->>'title', '') AS title,
       rr.payload AS response_payload
FROM checklist.human_requests hr
JOIN checklist.request_responses rr
  ON rr.project_id = hr.project_id AND rr.request_id = hr.id
WHERE hr.project_id = $1::text
  AND hr.task_id = ANY($2::text[])
  AND hr.state = 'answered'
  AND rr.origin IN ('owner_verified', 'legacy_human')
  AND COALESCE(rr.payload->>'action', 'send') IN ('send', 'answered')
ORDER BY rr.created_at DESC, rr.id DESC
LIMIT 50
