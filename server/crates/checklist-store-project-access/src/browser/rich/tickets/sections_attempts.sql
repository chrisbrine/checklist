SELECT jsonb_build_object('id',a.id,'project_id',a.project_id,'task_id',a.task_id,'revision',a.revision::text,
  'phase',a.phase,'state',a.state,'parent_attempt_id',a.parent_attempt_id,
  'last_checkpoint_at',a.details->>'last_checkpoint','holder',COALESCE(a.details->>'actor_display',s.details->>'label'),
  'checkpoint',COALESCE(a.details->>'progress',a.details->>'checkpoint_summary'),'outcome',a.details->>'outcome','started_at',a.started_at,'ended_at',a.ended_at)
 FROM checklist.attempts a LEFT JOIN checklist.sessions s ON s.id=a.session_id
 WHERE a.project_id=$1 AND a.task_id=$2 ORDER BY a.started_at DESC NULLS LAST,a.id LIMIT $3 OFFSET $4
