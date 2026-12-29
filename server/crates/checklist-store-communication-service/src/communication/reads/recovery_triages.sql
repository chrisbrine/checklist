SELECT o.project_id::text AS project_id,
       (o.authorization_generation = $3) AS can_resume_gen,
       jsonb_build_object(
           'tool', 'work_resume',
           'kind', 'read',
           'arguments', jsonb_build_object('project_id', o.project_id, 'triage_id', o.triage_id),
           'reason', 'Inspect resume state for Triage ' || t.key || ' (' || t.name || ') after authorization generation changed.'
       ) AS work_resume_action,
       jsonb_build_object(
           'tool', 'triage_orchestrate',
           'kind', 'command',
           'arguments', jsonb_build_object(
               'project_id', o.project_id,
               'triage_id', o.triage_id,
               'expected_revision', t.revision,
               'action', 'resume',
               'reason', 'Resume the same verified native conversation'
           ),
           'reason', 'Resume Triage ' || t.key || ' (' || t.name || ') at the current authorization generation before acknowledging carried-over deliveries.'
       ) AS triage_resume_action,
       jsonb_build_object(
           'triage_id', o.triage_id,
           'key', t.key,
           'name', t.name,
           'orchestration_id', o.id,
           'expected_revision', t.revision,
           'orchestration_connection', 'recovery_required'
       ) AS recovery_triage
FROM checklist.triage_orchestrations o
JOIN checklist.triages t ON t.project_id = o.project_id AND t.id = o.triage_id
WHERE o.project_id = ANY($1::text[])
  AND o.session_id = $2
  AND o.ended_at IS NULL
  AND o.state = 'active'
  AND NOT t.archived
  AND ($5::text IS NULL OR o.triage_id = $5)
  AND (o.authorization_generation < $3
       OR COALESCE(o.details->'binding_generation', to_jsonb(o.authorization_generation)) IS DISTINCT FROM to_jsonb($3::bigint))
  AND ($4::text IS NULL
       OR EXISTS (
           SELECT 1 FROM checklist.triage_memberships tm
           WHERE tm.project_id = o.project_id AND tm.triage_id = o.triage_id
             AND tm.task_id = $4 AND tm.exited_at IS NULL
       )
       OR EXISTS (
           SELECT 1 FROM checklist.deliveries d
           JOIN checklist.messages m ON m.project_id = d.project_id AND m.id = d.message_id
           WHERE d.recipient_session_id = $2 AND d.recipient_generation < $3
             AND d.project_id = o.project_id AND d.state = 'queued'
             AND m.task_id = $4
             AND COALESCE(d.details->>'triage_id', m.triage_id) = o.triage_id
       ))
ORDER BY o.project_id COLLATE "C", o.triage_id COLLATE "C"
LIMIT 20
