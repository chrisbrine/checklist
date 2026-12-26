(r.task_id IS NULL OR EXISTS (SELECT FROM checklist.tickets rt
 WHERE (rt.project_id,rt.id)=(r.project_id,r.task_id) AND NOT rt.trashed AND NOT rt.purged))
AND r.state IN ('open','pending','answered','resolved','canceled','cancelled')
AND (scope.owner OR COALESCE(r.details->>'kind',r.form->>'kind','')
    NOT IN ('backup','recovery','owner_admission','configuration'))
