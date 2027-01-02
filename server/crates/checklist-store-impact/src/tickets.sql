SELECT t.id::text, t.key, t.revision::bigint, t.epic_id::text,
       COALESCE(t.priority,'normal') AS priority, COALESCE(t.kind,'work') AS kind,
       s.category AS status, t.readiness, t.active_attempt_id IS NOT NULL AS held,
       t.assigned_owner OR COALESCE(t.details->'planned_assignee' = '"human"'::jsonb,false)
          OR COALESCE(t.details->'planned_assignee'->>'kind'='human',false) AS human,
       EXISTS(SELECT 1 FROM checklist.review_requests rr
              WHERE rr.project_id=t.project_id AND rr.task_id=t.id AND rr.closed_at IS NULL) AS reviewing,
       COALESCE((SELECT jsonb_agg(jsonb_build_object(
                     'id',r.id,'revision',r.revision,'blocking',r.blocking,'snoozed',r.owner_snoozed)
                     ORDER BY r.id)
                 FROM checklist.human_requests r
                 WHERE r.project_id=t.project_id AND r.task_id=t.id AND r.state='pending'),'[]') AS requests
FROM checklist.tickets t
JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
WHERE t.project_id=$1 AND t.id=ANY($2::text[])
  AND NOT t.purged AND NOT t.archived AND NOT t.trashed
  AND COALESCE(t.details->>'disposition','open') <> 'superseded'
ORDER BY CASE t.priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
          WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END, t.key
