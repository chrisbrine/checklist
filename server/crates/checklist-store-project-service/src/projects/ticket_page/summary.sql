SELECT jsonb_strip_nulls(jsonb_build_object(
    'id',t.id,'project_id',t.project_id,'key',t.key,'title',t.title,'revision',t.revision,
    'status_id',t.status_id,'status_name',s.name,'status_category',s.category,
    'status_reason',t.details->'status_reason',
    'priority',t.priority,'kind',t.kind,'readiness',t.readiness,'epic_id',t.epic_id,
    'triage_id',g.id,'triage_name',g.name,'triage_entered_at',m.joined_at,
    'planned_assignee',plan.kind,
    'assignee_display',CASE WHEN plan.kind='human' THEN 'You'
        ELSE COALESCE(planned.details->>'label',t.details#>>'{planned_assignee,label}',planned.provider) END,
    'holder_display',COALESCE(holder.details->>'label',holder.provider),
    'orchestrator_display',orchestrator.display,
    'note_count',CASE WHEN $3 THEN (SELECT count(*) FROM checklist.messages n
        LEFT JOIN checklist.conversations c ON c.project_id=n.project_id AND c.id=n.conversation_id
        WHERE n.project_id=t.project_id AND n.task_id=t.id
          AND (n.conversation_id IS NULL OR c.owner_participant)) END,
    'attachment_count',(SELECT count(*) FROM checklist.attachments a
        WHERE a.project_id=t.project_id AND a.task_id=t.id AND NOT a.unlinked),
    'request_count',CASE WHEN $3 THEN (SELECT count(*) FROM checklist.human_requests r
        WHERE r.project_id=t.project_id AND r.task_id=t.id) END,
    'work_health',CASE WHEN jsonb_typeof(t.details->'work_health')='object' THEN jsonb_build_object(
        'check_open',COALESCE(jsonb_typeof(t.details#>'{work_health,open}')='object',false),
        'waiting',COALESCE(jsonb_typeof(t.details#>'{work_health,wait}')='object',false),
        'wait_overdue',t.details#>'{work_health,wait_overdue}'='true'::jsonb,
        'response_without_new_progress',t.details#>'{work_health,response_without_new_progress}'='true'::jsonb
    ) END,
    'created_at',t.created_at,'updated_at',t.updated_at,'closed_at',t.closed_at,'order',t.sort_order,
    'archived',t.archived,'trashed',t.trashed,
    'active_attempt_id',t.active_attempt_id,'disposition',t.details->>'disposition',
    'waiting_for_resource',left(live.wait,200),'active_progress',left(live.progress,200),
    'active_progress_truncated',CASE WHEN length(live.progress)>200 THEN true END
)) || CASE WHEN t.details ? 'active_verification_request_id'
    THEN jsonb_build_object('active_verification_request_id',t.details->'active_verification_request_id')
    ELSE '{}'::jsonb END
FROM checklist.tickets t
LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
LEFT JOIN checklist.triage_memberships m ON m.project_id=t.project_id AND m.task_id=t.id AND m.exited_at IS NULL
LEFT JOIN checklist.triages g ON g.project_id=m.project_id AND g.id=m.triage_id
LEFT JOIN checklist.sessions planned ON planned.id=t.assigned_session_id
LEFT JOIN checklist.attempts a ON a.project_id=t.project_id AND a.task_id=t.id AND a.id=t.active_attempt_id AND a.state='active'
LEFT JOIN checklist.sessions holder ON holder.id=a.session_id
CROSS JOIN LATERAL (SELECT
    nullif(btrim(regexp_replace(a.details->>'waiting_for_resource','\s+',' ','g')),'') AS wait,
    nullif(btrim(regexp_replace(a.details->>'progress','\s+',' ','g')),'') AS progress) live
CROSS JOIN LATERAL (SELECT COALESCE(t.details#>>'{planned_assignee,kind}',
    CASE WHEN jsonb_typeof(t.details->'planned_assignee')='string' THEN t.details->>'planned_assignee' END,
    CASE WHEN t.assigned_owner THEN 'human' WHEN t.assigned_session_id IS NOT NULL THEN 'agent' END) AS kind) plan
LEFT JOIN LATERAL (
    SELECT COALESCE(o.details->>'actor_display',os.details->>'label',os.provider) AS display
    FROM checklist.triage_orchestrations o JOIN checklist.sessions os ON os.id=o.session_id
    WHERE o.project_id=g.project_id AND o.triage_id=g.id AND o.ended_at IS NULL AND o.state='active'
    ORDER BY o.revision DESC LIMIT 1
) orchestrator ON true
WHERE t.project_id=$1 AND t.id=ANY($2::text[])
