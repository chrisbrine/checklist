SELECT tm.task_id::text FROM checklist.triage_memberships tm
JOIN checklist.tickets t ON t.project_id = tm.project_id AND t.id = tm.task_id
 AND NOT t.purged AND NOT t.trashed AND NOT t.archived
WHERE tm.project_id = $1::text AND tm.triage_id = $2::text AND tm.exited_at IS NULL
ORDER BY tm.task_id LIMIT 200
