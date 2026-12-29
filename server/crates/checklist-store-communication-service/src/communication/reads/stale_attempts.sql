SELECT a.project_id::text AS project_id,
       jsonb_build_object(
           'tool', 'work_resume',
           'kind', 'read',
           'arguments', jsonb_build_object(
               'project_id', a.project_id,
               'task_id', a.task_id,
               'attempt_id', a.id
           ),
           'reason', 'Inspect resume state for ' || t.key || ' after authorization generation changed before recovering the claim or acknowledging prior-generation deliveries.'
       ) AS work_resume_action
FROM checklist.attempts a
JOIN checklist.tickets t ON t.project_id = a.project_id AND t.id = a.task_id
WHERE a.session_id = $2
  AND a.authorization_generation < $3
  AND a.state = 'active'
  AND a.project_id = ANY($1::text[])
  AND NOT t.purged AND NOT t.archived
  AND ($4::text IS NULL OR a.task_id = $4)
  AND ($5::text IS NULL OR a.id = $5)
ORDER BY a.project_id COLLATE "C", a.task_id COLLATE "C"
LIMIT 20
