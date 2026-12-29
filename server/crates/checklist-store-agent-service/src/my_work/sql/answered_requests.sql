SELECT 'answered_requests'::text AS section,
       NULL::int4 AS k_prio,
       NULL::bigint AS k_int,
       resp.created_at AS k_ts,
       NULL::text AS k_str,
       r.id::text AS k_id,
       jsonb_build_object(
           'kind', 'answered_request',
           'priority_rank', 2,
           'project_id', r.project_id::text,
           'request_id', r.id::text,
           'response_id', resp.id::text,
           'answered_at', to_char(resp.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
           'task_id', r.task_id::text,
           'key', t.key,
           'title', COALESCE(t.title, r.form->>'title', r.details->>'title', 'Owner request'),
           'responsible_role', 'implementer',
           'reason', 'Owner answered a human request on your work.',
           'next_action', CASE WHEN r.task_id IS NULL THEN
               jsonb_build_object('tool', 'session_inbox', 'kind', 'read', 'arguments', jsonb_build_object('project_id', r.project_id::text))
           ELSE
               jsonb_build_object('tool', 'task_context', 'kind', 'read', 'arguments', jsonb_build_object('project_id', r.project_id::text, 'task_id', r.task_id::text))
           END
       ) AS item
FROM checklist.human_requests r
JOIN LATERAL (
    SELECT id, created_at FROM checklist.request_responses rr
    WHERE rr.project_id = r.project_id AND rr.request_id = r.id
    ORDER BY rr.created_at DESC, rr.id DESC LIMIT 1
) resp ON true
LEFT JOIN checklist.tickets t ON t.project_id = r.project_id AND t.id = r.task_id
WHERE r.project_id = ANY($1::text[]) AND r.state = 'answered'
  AND (t.id IS NULL OR (NOT t.purged AND NOT t.trashed AND NOT t.archived AND t.closed_at IS NULL))
  AND (r.requester_session_id = $2
       OR EXISTS (SELECT 1 FROM checklist.attempts a
                  WHERE a.project_id = r.project_id AND a.task_id = r.task_id
                    AND a.session_id = $2 AND a.state = 'active'))
  AND ($5::timestamptz IS NULL OR (resp.created_at, r.id) < ($5, $6))
ORDER BY resp.created_at DESC, r.id DESC
LIMIT $3
