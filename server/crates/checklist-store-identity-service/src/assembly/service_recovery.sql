SELECT jsonb_build_object(
    'summary_id',(c.details->>'observation_ref')||':'||($3::bigint)::text,
    'project_id',c.project_id,'session_id',c.parent_id,'native_closure_ref',c.details->>'observation_ref',
    'closed_at',c.created_at,'claims_restored',false,'reading_is_acknowledgment',false,
    'recovery_required_orchestrations',$4::jsonb,
    'released_claims',COALESCE((SELECT jsonb_agg(claim) FROM (
        SELECT jsonb_build_object('attempt_id',a.id,'task_id',t.id,'key',t.key,'title',t.title,
          'released_at',a.ended_at,'reason','Verified native closure.',
          'recovery_step','Read task_context, then use ordinary claim pickup if eligible.') AS claim
        FROM checklist.attempts a JOIN checklist.tickets t USING (project_id)
        WHERE a.project_id=$1 AND a.session_id=$2 AND t.id=a.task_id AND NOT t.purged
          AND a.state='released' AND a.details->>'native_closure_ref'=c.details->>'observation_ref'
        ORDER BY a.ended_at DESC,a.id LIMIT 64
    ) q),'[]'::jsonb),
    'fenced_notices',COALESCE((SELECT jsonb_agg(notice) FROM (
        SELECT jsonb_build_object('delivery_id',d.id,'message_id',d.message_id,'state',d.state,'created_at',d.created_at) AS notice
        FROM checklist.deliveries d WHERE d.project_id=$1 AND d.recipient_session_id=$2
          AND d.recipient_generation::text=c.details->>'old_authorization_generation'
          AND d.state='fenced' AND d.details->>'fence_reason'='native_closure'
        ORDER BY d.created_at DESC,d.id LIMIT 64
    ) q),'[]'::jsonb))
FROM checklist.workflow_records c
JOIN checklist.sessions s ON s.id=c.parent_id AND s.provider=c.details->>'provider'
WHERE c.project_id=$1 AND c.parent_id=$2 AND c.family='native_closure' AND c.state='released'
  AND (c.details->>'old_authorization_generation')::bigint<$3
ORDER BY c.created_at DESC,c.id LIMIT 1
