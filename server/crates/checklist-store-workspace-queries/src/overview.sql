WITH RECURSIVE selection AS MATERIALIZED (
    SELECT key AS surface,value::bigint AS page_limit FROM jsonb_each_text($2)
), tickets AS NOT MATERIALIZED (
    SELECT t.*,s.category,completion.completed_at,
        jsonb_build_object('id',t.id,'project_id',t.project_id,'key',left(t.key,128),
            'title',left(t.title,256),'revision',t.revision,'status_id',t.status_id,
            'status_category',s.category,'status_name',left(s.name,128),'readiness',t.readiness,
            'completed_at',completion.completed_at) AS summary
    FROM checklist.tickets t JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
    CROSS JOIN LATERAL (SELECT CASE WHEN pg_input_is_valid(t.details->>'completed_at','timestamp with time zone')
        THEN (t.details->>'completed_at')::timestamptz ELSE t.closed_at END AS completed_at) completion
    WHERE t.project_id::text=ANY($1::text[]) AND NOT t.purged AND NOT t.trashed
), project_counts AS (
    SELECT project.id, COALESCE(c.ticket_count, 0)::bigint AS ticket_count
    FROM unnest($1::text[]) AS project(id)
    LEFT JOIN (
        SELECT tc.project_id, sum(tc.ticket_count)::bigint AS ticket_count
        FROM checklist.ticket_category_counters tc
        WHERE tc.project_id = ANY($1::text[]) AND tc.bucket = 'open'
        GROUP BY tc.project_id
    ) c ON c.project_id = project.id
    WHERE EXISTS (SELECT FROM selection WHERE surface='project_counts')
), eligible AS NOT MATERIALIZED (
    SELECT t.* FROM tickets t
    WHERE NOT t.archived AND t.readiness='ready' AND t.active_attempt_id IS NULL
        AND t.details->>'active_verification_request_id' IS NULL
        AND coalesce(t.details->>'disposition','')<>'superseded'
        AND NOT EXISTS (SELECT FROM checklist.human_requests r WHERE (r.project_id,r.task_id)=(t.project_id,t.id)
            AND r.blocking AND r.state NOT IN ('answered','resolved','cancelled','canceled','superseded'))
        AND NOT EXISTS (SELECT FROM checklist.relations r
            LEFT JOIN checklist.tickets p ON (p.project_id,p.id)=(r.project_id,r.target_task_id)
            LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(p.project_id,p.status_id)
            WHERE (r.project_id,r.source_task_id)=(t.project_id,t.id)
                AND r.state<>'removed' AND coalesce(r.required,true) AND r.relation='depends_on'
                AND (r.state='unresolved' OR s.category IS DISTINCT FROM 'done' OR p.purged OR p.trashed
                    OR p.details->>'disposition'='superseded'))
), health_tickets AS MATERIALIZED (
    SELECT t.* FROM tickets t WHERE NOT t.archived
        AND EXISTS (SELECT FROM selection WHERE surface IN ('needs_active','needs_quiet','needs_recovery'))
), active_attempts AS MATERIALIZED (
    SELECT a.* FROM health_tickets t JOIN checklist.attempts a
        ON (a.project_id,a.task_id,a.id)=(t.project_id,t.id,t.active_attempt_id)
    WHERE a.state='active' AND a.parent_attempt_id IS NULL
), active_tree(project_id,task_id,root_id,id,health_progress_at) AS (
    SELECT a.project_id::text,a.task_id::text,a.id::text,a.id::text,a.health_progress_at FROM active_attempts a
    UNION
    SELECT a.project_id::text,a.task_id::text,p.root_id,a.id::text,a.health_progress_at FROM active_tree p
    JOIN checklist.attempts a ON (a.project_id,a.task_id,a.parent_attempt_id)=(p.project_id,p.task_id,p.id)
    WHERE a.state IN ('active','released','submitted','finished','completed')
), child_progress AS (
    SELECT project_id,task_id,root_id,max(health_progress_at) AS last_progress
    FROM active_tree GROUP BY project_id,task_id,root_id
), attempt_facts AS (
    SELECT a.project_id,a.task_id,a.id,a.phase,a.session_id,a.authorization_generation,a.started_at,
        greatest(p.last_progress,CASE WHEN pg_input_is_valid(a.details->>'last_checkpoint','timestamp with time zone')
            THEN (a.details->>'last_checkpoint')::timestamptz END) AS last_checkpoint,
        nullif(left(a.details->>'waiting_for_resource',200),'') AS resource_wait,
        CASE WHEN (a.authority_incarnation,a.authority_epoch)=(x.incarnation,x.authority_epoch)
                 AND (a.session_id='human' OR (a.session_id IS NULL AND a.authorization_generation IS NULL
                     AND a.principal IS NOT NULL AND a.token_verifier IS NOT NULL)) THEN 'owner'
             WHEN s.state='ended' OR s.ended_at IS NOT NULL THEN 'ended'
             WHEN s.state='revoked' OR i.revoked_at IS NOT NULL OR g.revoked_at IS NOT NULL THEN 'revoked'
             WHEN s.state='active' AND (s.id,s.principal,s.authorization_generation)=(a.session_id,a.principal,a.authorization_generation)
                 AND (i.principal,i.generation)=(s.principal,s.authorization_generation)
                 AND g.project_id IS NOT NULL AND (a.authority_incarnation,a.authority_epoch)=(x.incarnation,x.authority_epoch)
                 AND NOT coalesce(a.details->'policy_authority_revoked'='true',false) THEN 'active'
             ELSE 'unknown' END AS session_state,
        left(coalesce(s.details->>'native_conversation_title',s.details->>'label',i.display_label),128) AS session_label,
        left(s.provider,64) AS provider
    FROM active_attempts a CROSS JOIN checklist.installation x
    LEFT JOIN child_progress p ON (p.project_id,p.task_id,p.root_id)=(a.project_id,a.task_id,a.id)
    LEFT JOIN checklist.sessions s ON s.id=a.session_id
    LEFT JOIN checklist.issuer_bindings i ON i.id=s.id AND i.kind='agent_session'
    LEFT JOIN checklist.project_grants g ON (g.project_id,g.issuer_id)=(a.project_id,s.id)
), health AS (
    SELECT t.project_id,t.id,t.updated_at,
        CASE WHEN t.category='blocked' OR a.session_state IN ('ended','revoked','unknown') THEN 'needs_recovery'
             WHEN attention.current OR (a.session_state='active' AND a.resource_wait IS NULL
                 AND coalesce(a.last_checkpoint,a.started_at)> '-infinity'::timestamptz
                 AND coalesce(a.last_checkpoint,a.started_at)<=statement_timestamp()-interval '30 minutes') THEN 'needs_quiet'
             WHEN t.category='active' AND a.session_state IN ('active','owner') THEN 'needs_active' END AS surface,
        t.summary || CASE WHEN a.id IS NULL THEN '{}'::jsonb ELSE jsonb_build_object('active_work',
            jsonb_strip_nulls(jsonb_build_object('attempt_id',a.id,'phase',a.phase,'session_id',a.session_id,
                'last_checkpoint',a.last_checkpoint,'session_state',a.session_state,'provider',a.provider,
                'session_label',a.session_label,'waiting_for_resource',a.resource_wait))) END AS data
    FROM health_tickets t LEFT JOIN attempt_facts a ON (a.project_id,a.task_id)=(t.project_id,t.id)
    CROSS JOIN LATERAL (SELECT CASE WHEN a.id IS NULL THEN t.category='active'
            AND t.details#>'{work_health,attention}'='true'
        ELSE t.details#>>'{work_health,target,id}'=a.id
            AND t.details#>>'{work_health,target,session_id}'=a.session_id
            AND t.details#>>'{work_health,target,generation}'=a.authorization_generation::text
            AND (t.details#>'{work_health,response_without_new_progress}'='true'
                OR t.details#>'{work_health,wait_overdue}'='true'
                OR t.details#>>'{work_health,open,silence_id}' IS NOT NULL) END AS current) attention
), reviews AS NOT MATERIALIZED (
    SELECT r.id,r.project_id,r.task_id,r.verdict,r.actor,r.created_at,r.title,r.key
    FROM unnest($1::text[]) AS proj(id)
    CROSS JOIN LATERAL (
        SELECT r.id,r.project_id,r.task_id,r.verdict,r.actor,r.created_at,t.title,t.key
        FROM checklist.reviews r
        JOIN checklist.tickets t ON (t.project_id,t.id)=(r.project_id,r.task_id)
        WHERE r.project_id=proj.id AND NOT t.purged
        ORDER BY r.created_at DESC, r.id DESC
        LIMIT 3
    ) r
    WHERE EXISTS (SELECT FROM selection WHERE surface='recent_reviews')
), candidates(surface,project_id,id,occurred,data) AS (
    SELECT h.surface,h.project_id,h.id,h.updated_at,h.data FROM health h
    WHERE EXISTS (SELECT FROM selection s WHERE s.surface=h.surface)
    UNION ALL
    SELECT 'needs_pickup',t.project_id,t.id,t.updated_at,t.summary FROM eligible t
    WHERE t.category='queued' AND NOT t.assigned_owner
        AND coalesce(t.details#>>'{planned_assignee,kind}',t.details->>'planned_assignee','')<>'human'
        AND EXISTS (SELECT FROM selection WHERE surface='needs_pickup')
    UNION ALL
    SELECT 'needs_review',t.project_id,t.id,t.updated_at,t.summary FROM eligible t
    WHERE t.category='review' AND coalesce(t.details->>'pending_policy_revision','0')='0'
        AND EXISTS (SELECT FROM checklist.review_requests r WHERE (r.project_id,r.task_id,r.manifest_id)
            =(t.project_id,t.id,t.current_manifest_id) AND r.state='queued' AND r.gate<>'human_approval')
        AND EXISTS (SELECT FROM selection WHERE surface='needs_review')
    UNION ALL
    SELECT 'completed_since',t.project_id,t.id,t.completed_at,t.summary FROM tickets t
    WHERE t.category IN ('done','completed') AND t.completed_at>$3::text::timestamptz
        AND EXISTS (SELECT FROM selection WHERE surface='completed_since')
    UNION ALL
    SELECT 'recent_reviews',r.project_id,r.id,r.created_at,jsonb_build_object(
        'id',r.id,'project_id',r.project_id,'task_id',r.task_id,'task_title',left(r.title,256),
        'task_key',left(r.key,128),'verdict',r.verdict,'actor',r.actor,'created_at',r.created_at)
    FROM reviews r
), ranked AS (
    SELECT c.surface,c.id,c.data,
        row_number() OVER(PARTITION BY surface ORDER BY occurred DESC NULLS LAST,project_id DESC,id DESC) AS ordinal
    FROM candidates c
    UNION ALL
    -- Match the shared project_counts.sql order before computing the cursor basis and page.
    SELECT 'project_counts',c.id,jsonb_build_object('id',c.id,'project_id',c.id,'ticket_count',c.ticket_count),
        row_number() OVER(ORDER BY c.ticket_count DESC,p.name COLLATE checklist.ticket_label_order,
            p.storage_order,p.id COLLATE "C")
    FROM project_counts c JOIN checklist.projects p ON p.id=c.id
)
SELECT s.surface,s.page_limit AS limit,count(r.id) AS total,
    encode(checklist.owner_inbox_digest(sha256(convert_to(r.data::text,'UTF8')) ORDER BY r.ordinal),'hex') AS basis,
    coalesce(jsonb_agg(r.data ORDER BY r.ordinal) FILTER(WHERE r.ordinal>$4 AND r.ordinal<=$4+s.page_limit),'[]'::jsonb) AS rows
FROM selection s LEFT JOIN ranked r ON r.surface=s.surface GROUP BY s.surface,s.page_limit
