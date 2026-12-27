WITH target AS (
  SELECT t.*, s.category AS raw_category, s.name AS status_name,
         p.archived AS project_archived, COALESCE(p.details->'policy', '{}'::jsonb) AS project_policy,
         p.details->'work_health_settings' AS health_settings,
         COALESCE((t.details->>'acceptance_revision')::bigint, 1) AS acc_rev
  FROM checklist.tickets t
  JOIN checklist.projects p ON p.id = t.project_id
  JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
  WHERE t.project_id = $1 AND t.id = $2 AND NOT t.purged
), open_reqs AS (
  SELECT r.id, r.created_at
  FROM target t
  JOIN checklist.human_requests r ON r.project_id = t.project_id AND r.task_id = t.id
  CROSS JOIN (SELECT $4::boolean AS owner) scope
  WHERE $3::boolean
    AND NOT t.project_archived
    AND r.state IN ('pending', 'open')
    AND NOT r.owner_snoozed
    AND (
