SELECT
  (SELECT count(*) FROM checklist.human_requests
    WHERE project_id=ANY($1::text[]) AND state NOT IN ('answered','canceled','cancelled','superseded','resolved')),
  (SELECT count(*) FROM checklist.tickets t LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
    WHERE t.project_id=ANY($1::text[]) AND NOT t.archived AND NOT t.trashed AND NOT t.purged
      AND COALESCE(s.category,'') NOT IN ('done','completed','canceled','cancelled')
      AND (t.assigned_owner OR t.details->>'planned_assignee'='human' OR t.details->'planned_assignee'->>'kind'='human' OR t.details->>'assignee'='human'))
