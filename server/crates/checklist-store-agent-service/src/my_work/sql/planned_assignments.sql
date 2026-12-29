SELECT 'planned_assignments'::text AS section,
       q.prio AS k_prio,
       q.storage_order::bigint AS k_int,
       NULL::timestamptz AS k_ts,
       NULL::text AS k_str,
       q.task_id AS k_id,
       jsonb_build_object(
           'claim_state', 'planned_unclaimed',
           'project_id', q.project_id,
           'task_id', q.task_id,
           'key', q.key,
           'title', q.title,
           'task_revision', q.rev,
           'priority', COALESCE(q.priority, 'normal'),
           'readiness', q.readiness,
           'pickup_eligible', q.ready,
           'responsible_role', 'implementer',
           'reason', CASE WHEN q.ready THEN 'Planned for your session (not yet claimed).'
                          ELSE 'Planned for your session; waiting on readiness or prerequisites.' END,
           'next_action', CASE WHEN q.ready THEN
               jsonb_build_object('tool', 'work_claim', 'kind', 'command', 'arguments', jsonb_build_object('project_id', q.project_id, 'task_id', q.task_id, 'expected_revision', q.rev, 'phase', 'implementation', 'policy_revision', q.policy_rev))
           ELSE
               jsonb_build_object('tool', 'task_context', 'kind', 'read', 'arguments', jsonb_build_object('project_id', q.project_id, 'task_id', q.task_id))
           END
       ) AS item
FROM (
    SELECT t.project_id::text AS project_id, t.id::text AS task_id, t.key, t.title, t.priority,
           t.revision::bigint AS rev, t.readiness, proj.policy_revision::bigint AS policy_rev,
           t.storage_order,
           (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                 WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4 AS prio,
           (t.readiness = 'ready' AND NOT EXISTS (
               SELECT 1 FROM checklist.relations r
               LEFT JOIN checklist.tickets p ON p.project_id = r.project_id AND p.id = r.target_task_id AND r.state <> 'unresolved'
               LEFT JOIN checklist.statuses ps ON ps.project_id = p.project_id AND ps.id = p.status_id
               WHERE r.project_id = t.project_id AND r.source_task_id = t.id
                 AND r.relation = 'depends_on' AND r.state <> 'removed' AND COALESCE(r.required, true)
                 AND (p.id IS NULL OR p.purged OR p.trashed OR COALESCE(p.details->>'disposition', 'open') = 'superseded' OR COALESCE(ps.category, '') <> 'done')
           )) AS ready
    FROM checklist.tickets t
    JOIN checklist.projects proj ON proj.id = t.project_id
    JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
    WHERE t.project_id = ANY($1::text[]) AND t.assigned_session_id = $2
      AND NOT t.purged AND NOT t.trashed AND NOT t.archived
      AND COALESCE(t.details->>'disposition', 'open') <> 'superseded'
      AND s.category = 'queued'
      AND NOT EXISTS (SELECT 1 FROM checklist.attempts a
                      WHERE a.project_id = t.project_id AND a.task_id = t.id AND a.state = 'active')
      AND ($14::int4 IS NULL OR (
          (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4,
          t.storage_order, t.id
      ) > ($14, $15, $16))
    ORDER BY prio ASC, t.storage_order ASC, t.id ASC
    LIMIT $3
) q
