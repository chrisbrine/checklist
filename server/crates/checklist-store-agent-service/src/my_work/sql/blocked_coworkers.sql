SELECT 'blocked_coworkers'::text AS section,
       (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
             WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4 AS k_prio,
       NULL::bigint AS k_int,
       NULL::timestamptz AS k_ts,
       COALESCE(t.key, '') AS k_str,
       t.id::text AS k_id,
       jsonb_build_object(
           'kind', 'blocked_coworker',
           'priority_rank', 4,
           'project_id', t.project_id::text,
           'task_id', t.id::text,
           'key', t.key,
           'title', t.title,
           'priority', COALESCE(t.priority, 'normal'),
           'triage_key', g.key,
           'waiting_for_resource', a.details->>'waiting_for_resource',
           'responsible_role', 'coordinator',
           'reason', CASE WHEN a.details->>'waiting_for_resource' IS NOT NULL THEN
               'Coworker in ' || g.key || ' is waiting for resource: ' || (a.details->>'waiting_for_resource')
           ELSE
               'Ticket in ' || g.key || ' is in status category ' || s.category || '.'
           END,
           'next_action', jsonb_build_object('tool', 'task_context', 'kind', 'read', 'arguments', jsonb_build_object('project_id', t.project_id::text, 'task_id', t.id::text))
       ) AS item
FROM checklist.triage_orchestrations o
JOIN checklist.triages g ON g.project_id = o.project_id AND g.id = o.triage_id
JOIN checklist.triage_memberships m
  ON m.project_id = g.project_id AND m.triage_id = g.id AND m.exited_at IS NULL
JOIN checklist.tickets t ON t.project_id = m.project_id AND t.id = m.task_id
JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
LEFT JOIN checklist.attempts a
  ON a.project_id = t.project_id AND a.task_id = t.id AND a.state = 'active' AND a.parent_attempt_id IS NULL
WHERE o.project_id = ANY($1::text[]) AND o.session_id = $2 AND o.ended_at IS NULL
  AND NOT g.archived
  AND NOT t.purged AND NOT t.trashed AND NOT t.archived
  AND ((a.session_id IS NOT NULL AND a.session_id <> $2
        AND a.details->>'waiting_for_resource' IS NOT NULL)
       OR s.category = 'blocked')
  AND ($7::int4 IS NULL OR (
      (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
            WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4,
      COALESCE(t.key, ''), t.id
  ) > ($7, $8, $9))
ORDER BY k_prio ASC, COALESCE(t.key, '') ASC, t.id ASC
LIMIT $3
