CROSS JOIN LATERAL (
  SELECT count(*) AS total,
         count(DISTINCT t.status_id) = 1 AS uniform,
         min(s.name) AS label
  FROM checklist.triage_memberships m
  JOIN checklist.tickets t ON (t.project_id, t.id) = (m.project_id, m.task_id)
  LEFT JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
  WHERE m.project_id = g.project_id AND m.triage_id = g.id
    AND m.exited_at IS NULL AND NOT t.trashed AND NOT t.purged
) members
LEFT JOIN LATERAL (
  SELECT jsonb_agg(jsonb_build_object('category', c.category, 'name', c.name, 'count', c.cnt::text)
    ORDER BY CASE lower(c.category)
      WHEN 'active' THEN 0 WHEN 'in_progress' THEN 0 WHEN 'working' THEN 0
      WHEN 'review' THEN 1 WHEN 'in_review' THEN 1 WHEN 'ready' THEN 2 WHEN 'queued' THEN 3
      WHEN 'blocked' THEN 4 WHEN 'parked' THEN 5 WHEN 'draft' THEN 6
      WHEN 'done' THEN 7 WHEN 'completed' THEN 7 WHEN 'canceled' THEN 8 WHEN 'cancelled' THEN 8
      ELSE 99 END, c.name) AS list
  FROM (
    SELECT COALESCE(s.category, 'unknown') AS category,
           COALESCE(s.name, '') AS name,
           count(*) AS cnt
    FROM checklist.triage_memberships m
    JOIN checklist.tickets t ON (t.project_id, t.id) = (m.project_id, m.task_id)
    LEFT JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
    WHERE m.project_id = g.project_id AND m.triage_id = g.id
      AND m.exited_at IS NULL AND NOT t.trashed AND NOT t.purged
    GROUP BY COALESCE(s.category, 'unknown'), COALESCE(s.name, '')
  ) c
) counts ON true
LEFT JOIN LATERAL (
  SELECT
    CASE WHEN o.ended_at IS NULL AND s.id IS NOT NULL THEN jsonb_build_object(
      'label', COALESCE(o.details->>'actor_display', s.details->>'label', 'Agent'),
      'provider', s.provider,
      'current', (s.authorization_generation = o.authorization_generation AND s.ended_at IS NULL)
    ) END AS orchestrator,
    jsonb_build_object(
      'state', o.state,
      'connection', CASE WHEN o.state = 'active' THEN
        CASE WHEN s.authorization_generation = o.authorization_generation AND s.ended_at IS NULL
             THEN 'current' ELSE 'recovery_required' END
      END,
      'progress', nullif(btrim(o.details->>'progress'), ''),
      'started_at', o.started_at
    ) AS orchestration
  FROM checklist.triage_orchestrations o
  LEFT JOIN checklist.sessions s ON s.id = o.session_id
  WHERE o.project_id = g.project_id AND o.triage_id = g.id
  ORDER BY o.ended_at DESC NULLS FIRST, o.revision DESC
  LIMIT 1
) orch ON true
