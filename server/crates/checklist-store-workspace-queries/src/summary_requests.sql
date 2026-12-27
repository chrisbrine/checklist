WITH matching AS MATERIALIZED (
    SELECT r.storage_order,r.details || r.form || jsonb_strip_nulls(jsonb_build_object(
        'id',r.id,'project_id',r.project_id,'task_id',r.task_id,'revision',r.revision,
        'state',r.state,'blocking',r.blocking,'created_at',r.created_at,'form_revision',r.form_revision,
        'task_key',COALESCE(t.key,''),'project_name',p.name)) AS request
    FROM checklist.human_requests r JOIN checklist.projects p ON p.id=r.project_id
    LEFT JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.task_id
    WHERE r.project_id=ANY($1::text[]) AND r.state NOT IN ('answered','canceled','cancelled','superseded','resolved')
      AND ($2='' OR checklist.ticket_contains(COALESCE(r.form->>'title',r.details->>'title','') || ' ' ||
        COALESCE(t.key,'') || ' ' || p.name,$3,$4)))
SELECT (SELECT count(*) FROM matching),COALESCE((SELECT jsonb_agg(request ORDER BY storage_order)
    FROM (SELECT * FROM matching ORDER BY storage_order LIMIT 3) preview),'[]')
