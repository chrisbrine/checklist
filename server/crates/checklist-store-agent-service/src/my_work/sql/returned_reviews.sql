SELECT 'returned_reviews'::text AS section,
       NULL::int4 AS k_prio,
       NULL::bigint AS k_int,
       NULL::timestamptz AS k_ts,
       q.sort_key AS k_str,
       q.task_id AS k_id,
       jsonb_build_object(
           'kind', 'returned_review',
           'priority_rank', 3,
           'project_id', q.project_id,
           'task_id', q.task_id,
           'key', q.key,
           'title', q.title,
           'priority', COALESCE(q.priority, 'normal'),
           'task_revision', q.revision,
           'open_findings', q.open_findings,
           'responsible_role', 'implementer',
           'reason', 'Returned from review with ' || q.open_findings::text || ' open finding(s).',
           'next_action', jsonb_build_object('tool', 'task_context', 'kind', 'read', 'arguments', jsonb_build_object('project_id', q.project_id, 'task_id', q.task_id, 'detail_level', 'full'))
       ) AS item
FROM (
    SELECT DISTINCT t.project_id::text AS project_id, t.id::text AS task_id,
           COALESCE(t.key, '') AS sort_key, t.key, t.title,
           t.priority, t.revision::bigint AS revision,
           (SELECT count(*) FROM checklist.findings f
            WHERE f.project_id = t.project_id AND f.task_id = t.id AND f.state = 'open') AS open_findings
    FROM checklist.tickets t
    JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
    WHERE t.project_id = ANY($1::text[]) AND NOT t.purged AND NOT t.trashed AND NOT t.archived
      AND s.category IN ('queued', 'active', 'changes_requested')
      AND EXISTS (SELECT 1 FROM checklist.findings f
                  WHERE f.project_id = t.project_id AND f.task_id = t.id AND f.state = 'open')
      AND (EXISTS (SELECT 1 FROM checklist.attempts a
                   WHERE a.project_id = t.project_id AND a.task_id = t.id
                     AND a.session_id = $2 AND a.phase = 'implementation')
           OR EXISTS (SELECT 1 FROM checklist.triage_memberships m
                      JOIN checklist.triage_orchestrations o
                        ON o.project_id = m.project_id AND o.triage_id = m.triage_id AND o.ended_at IS NULL
                      WHERE m.project_id = t.project_id AND m.task_id = t.id
                        AND m.exited_at IS NULL AND o.session_id = $2))
      AND ($10::text IS NULL OR (COALESCE(t.key, ''), t.id) > ($10, $11))
    ORDER BY sort_key ASC, task_id ASC
    LIMIT $3
) q
