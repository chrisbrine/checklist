SELECT 'eligible_suggestions'::text AS section,
       (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
             WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4 AS k_prio,
       t.storage_order::bigint AS k_int,
       NULL::timestamptz AS k_ts,
       NULL::text AS k_str,
       t.id::text AS k_id,
       jsonb_build_object(
           'claim_state', 'unclaimed_suggestion',
           'project_id', t.project_id::text,
           'task_id', t.id::text,
           'key', t.key,
           'title', t.title,
           'task_revision', t.revision::bigint,
           'priority', COALESCE(t.priority, 'normal'),
           'progress', '',
           'responsible_role', 'implementer',
           'reason', 'Ready queued ticket with all required prerequisites satisfied.',
           'next_action', jsonb_build_object('tool', 'work_claim', 'kind', 'command', 'arguments', jsonb_build_object(
               'project_id', t.project_id::text, 'task_id', t.id::text, 'expected_revision', t.revision::bigint,
               'phase', 'implementation', 'policy_revision', proj.policy_revision::bigint
           ))
       ) AS item
FROM checklist.tickets t
JOIN checklist.projects proj ON proj.id = t.project_id
JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
WHERE $4::boolean
  AND t.project_id = ANY($1::text[]) AND NOT t.purged AND NOT t.trashed AND NOT t.archived
  AND t.readiness = 'ready' AND s.category = 'queued' AND NOT t.assigned_owner
  AND t.details->'planned_assignee' IS DISTINCT FROM '"human"'::jsonb
  AND t.details->'planned_assignee'->>'kind' IS DISTINCT FROM 'human'
  AND COALESCE(t.details->>'disposition', 'open') <> 'superseded'
  AND t.assigned_session_id IS DISTINCT FROM $2
  AND NOT EXISTS (SELECT 1 FROM checklist.attempts a
                  WHERE a.project_id = t.project_id AND a.task_id = t.id AND a.state = 'active')
  AND NOT EXISTS (SELECT 1 FROM checklist.relations r
       LEFT JOIN checklist.tickets p ON p.project_id = r.project_id AND p.id = r.target_task_id AND r.state <> 'unresolved'
       LEFT JOIN checklist.statuses ps ON ps.project_id = p.project_id AND ps.id = p.status_id
       WHERE r.project_id = t.project_id AND r.source_task_id = t.id
         AND r.relation = 'depends_on' AND r.state <> 'removed' AND COALESCE(r.required, true)
         AND (p.id IS NULL OR p.purged OR p.trashed OR COALESCE(p.details->>'disposition', 'open') = 'superseded' OR COALESCE(ps.category, '') <> 'done'))
  AND ($20::int4 IS NULL OR (
      (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
            WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4,
      t.storage_order, t.id
  ) > ($20, $21, $22))
ORDER BY k_prio ASC, t.storage_order ASC, t.id ASC
LIMIT $3
