)
  ) END,
  'file_count', CASE WHEN NOT t.trashed THEN (
    SELECT count(*)::text
    FROM checklist.attachments att
    WHERE att.project_id = t.project_id AND att.task_id = t.id AND NOT att.unlinked
  ) END,
  'entered_at', CASE WHEN NOT t.trashed THEN m.joined_at END,
  'created_at', t.created_at,
  'planned_kind', CASE
    WHEN t.trashed THEN NULL
    WHEN t.assigned_owner OR t.details->>'planned_assignee' = 'human'
         OR t.details#>>'{planned_assignee,kind}' = 'human' THEN 'human'
    WHEN t.assigned_session_id IS NOT NULL
         OR t.details#>>'{planned_assignee,kind}' = 'agent' THEN 'agent' END,
  'quiet_after', CASE
    WHEN NOT t.trashed AND NOT t.archived AND NOT p.archived AND a.id IS NOT NULL
         AND COALESCE((p.details->'work_health_settings'->>'enabled')::boolean, true)
         AND NOT COALESCE((t.details->'work_health'->>'withheld')::boolean, false)
         AND live.last_sign_at IS NOT NULL
    THEN live.last_sign_at + make_interval(
           mins => GREATEST(1, COALESCE((p.details->'work_health_settings'->>'inactivity_minutes')::int, 20))) END
)
