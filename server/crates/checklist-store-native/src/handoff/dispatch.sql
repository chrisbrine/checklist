SELECT COALESCE((
    SELECT jsonb_build_object('state','member','triage_id',t.id,'key',t.key,'name',t.name,
        'plan',o.id IS NULL,'orchestrator_session_id',o.session_id)
    FROM checklist.triage_memberships m JOIN checklist.triages t
      ON (t.project_id,t.id)=(m.project_id,m.triage_id)
    LEFT JOIN checklist.triage_orchestrations o ON (o.project_id,o.triage_id)=(t.project_id,t.id)
      AND o.ended_at IS NULL AND o.state='active'
    WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL AND NOT t.archived
),'{"state":"none"}'::jsonb) || jsonb_build_object('caller_triage',(
    SELECT jsonb_build_object('triage_id',t.id,'key',t.key,'name',t.name,'expected_revision',t.revision,
        'orchestration_connection',CASE WHEN c.current THEN 'current' ELSE 'recovery_required' END)
    FROM checklist.triage_orchestrations o JOIN checklist.triages t
      ON (t.project_id,t.id)=(o.project_id,o.triage_id)
    -- An orchestration bound to an earlier generation of this conversation needs resume (CL-613).
    CROSS JOIN LATERAL (SELECT o.authorization_generation=$4
      AND COALESCE(o.details->'binding_generation',to_jsonb(o.authorization_generation))=to_jsonb(o.authorization_generation)
      AS current) c
    WHERE o.project_id=$1 AND o.session_id=$3 AND o.state='active' AND o.ended_at IS NULL AND NOT t.archived
      AND (c.current OR COALESCE((o.details->>'binding_generation')::bigint,o.authorization_generation)<$4)
    ORDER BY c.current DESC LIMIT 1
))
