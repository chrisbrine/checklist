SELECT 'eligible_reviews'::text AS section,
       (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
             WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4 AS k_prio,
       NULL::bigint AS k_int,
       rr.created_at AS k_ts,
       NULL::text AS k_str,
       rr.id::text AS k_id,
       jsonb_build_object(
           'claim_state', 'unclaimed_review',
           'project_id', rr.project_id::text,
           'task_id', t.id::text,
           'key', t.key,
           'title', t.title,
           'task_revision', t.revision::bigint,
           'priority', COALESCE(t.priority, 'normal'),
           'review_request_id', rr.id::text,
           'target_manifest_id', rr.manifest_id::text,
           'gate', rr.gate,
           'responsible_role', 'reviewer',
           'reason', 'Open independent review request eligible for claim.',
           'next_action', jsonb_build_object('tool', 'work_claim', 'kind', 'command', 'arguments', jsonb_build_object(
               'project_id', rr.project_id::text, 'task_id', t.id::text, 'expected_revision', t.revision::bigint,
               'phase', 'review', 'policy_revision', proj.policy_revision::bigint,
               'review_request_id', rr.id::text, 'target_manifest_id', rr.manifest_id::text, 'gate', rr.gate
           ))
       ) AS item
FROM checklist.review_requests rr
JOIN checklist.projects proj ON proj.id = rr.project_id
JOIN checklist.tickets t ON t.project_id = rr.project_id AND t.id = rr.task_id
WHERE rr.project_id = ANY($1::text[]) AND rr.state = 'queued' AND rr.closed_at IS NULL
  AND rr.gate <> 'human_approval' AND rr.manifest_id = t.current_manifest_id
  AND NOT t.purged AND NOT t.trashed AND NOT t.archived
  AND NOT EXISTS (SELECT 1 FROM checklist.attempts a
                  WHERE a.project_id = rr.project_id AND a.task_id = rr.task_id
                    AND a.phase = 'review' AND a.state = 'active')
  AND NOT EXISTS (SELECT 1 FROM checklist.attempts c
                  WHERE c.project_id = rr.project_id AND c.task_id = rr.task_id
                    AND c.session_id = $2 AND c.phase = 'implementation')
  AND ($17::int4 IS NULL OR (
      (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
            WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4,
      rr.created_at, rr.id
  ) > ($17, $18, $19))
ORDER BY k_prio ASC, rr.created_at ASC, rr.id ASC
LIMIT $3
