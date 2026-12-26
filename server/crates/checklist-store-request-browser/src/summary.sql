jsonb_build_object('id',r.id,'project_id',r.project_id,'task_id',r.task_id,
  'revision',r.revision::text,'form_revision',r.form_revision::text,'blocking',r.blocking,
  'title',COALESCE(NULLIF(r.form->>'title',''),CASE WHEN scope.tickets THEN NULLIF(t.title,'') END,'Human Request'),
  'status',CASE WHEN r.state IN ('answered','resolved') THEN 'answered'
       WHEN r.state IN ('canceled','cancelled') THEN 'canceled'
       WHEN r.owner_snoozed THEN 'snoozed' ELSE 'open' END,'created_at',r.created_at,
  'kind','request','target_id',NULL,'round_id',NULL)
|| CASE WHEN scope.more THEN jsonb_build_object(
   'purpose',CASE WHEN v.id IS NOT NULL THEN 'review' WHEN r.task_id IS NULL THEN 'notice' ELSE 'question' END,
   'task_key',CASE WHEN scope.tickets THEN t.key END,
   'requester',CASE WHEN scope.agents THEN CASE WHEN r.requester_session_id IS NULL AND r.task_id IS NULL
       THEN r.requester_label ELSE COALESCE(NULLIF(s.details->>'label',''),'Agent') END END,
   'withheld',array_remove(ARRAY[CASE WHEN NOT scope.agents THEN 'requester' END,
       CASE WHEN NOT scope.tickets AND t.id IS NOT NULL THEN 'ticket' END],NULL))
   ELSE '{}'::jsonb END
