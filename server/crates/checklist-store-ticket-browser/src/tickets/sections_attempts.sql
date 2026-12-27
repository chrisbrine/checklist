SELECT jsonb_build_object(
  'id', a.id, 'project_id', a.project_id, 'task_id', a.task_id, 'revision', a.revision::text,
  'phase', a.phase, 'state', a.state, 'parent_attempt_id', a.parent_attempt_id,
  'last_checkpoint_at', a.details->>'last_checkpoint',
  'holder', CASE
    WHEN a.session_id IS NULL AND (a.principal IS NOT NULL OR a.details->>'origin' = 'owner_verified')
    THEN COALESCE(nullif(btrim(a.details->>'actor_display'), ''), 'You')
    ELSE COALESCE(a.details->>'actor_display', s.details->>'label') END,
  'checkpoint', COALESCE(a.details->>'progress', a.details->>'checkpoint_summary'),
  'outcome', a.details->>'outcome',
  'started_at', a.started_at, 'ended_at', a.ended_at,
  'provider', COALESCE(s.provider, nullif(btrim(a.details->>'provider'), '')),
  'is_owner', COALESCE(a.session_id IS NULL AND (a.principal IS NOT NULL OR a.details->>'origin' = 'owner_verified'), false),
  'is_current', COALESCE(t.active_attempt_id = a.id AND a.state = 'active', false),
  'waiting', left(nullif(btrim(regexp_replace(a.details->>'waiting_for_resource', '\s+', ' ', 'g')), ''), 200),
  'quiet_since', CASE
    WHEN t.active_attempt_id = a.id AND a.state = 'active'
         AND NOT t.trashed AND NOT t.archived AND NOT p.archived
         AND COALESCE((p.details->'work_health_settings'->>'enabled')::boolean, true)
         AND NOT COALESCE((t.details->'work_health'->>'withheld')::boolean, false)
         AND sig.last_sign_at IS NOT NULL
    THEN sig.last_sign_at + make_interval(
           mins => GREATEST(1, COALESCE((p.details->'work_health_settings'->>'inactivity_minutes')::int, 20))) END
)
FROM checklist.attempts a
JOIN checklist.tickets t ON (t.project_id, t.id) = (a.project_id, a.task_id)
JOIN checklist.projects p ON p.id = t.project_id
LEFT JOIN checklist.sessions s ON s.id = a.session_id
CROSS JOIN LATERAL (
  SELECT COALESCE(
    a.health_progress_at,
    CASE WHEN pg_input_is_valid(a.details->>'last_checkpoint', 'timestamptz')
         THEN (a.details->>'last_checkpoint')::timestamptz END,
    a.started_at
  ) AS last_sign_at
) sig
WHERE a.project_id = $1 AND a.task_id = $2
ORDER BY a.started_at DESC NULLS LAST, a.id LIMIT $3 OFFSET $4
