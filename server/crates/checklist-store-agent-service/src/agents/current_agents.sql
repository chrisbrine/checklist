WITH RECURSIVE session_base AS (
    SELECT p.id AS project_id, p.name AS project_name, s.id AS session_id,
           s.principal, s.authorization_generation,
           COALESCE(h.computer_id::text,'legacy:' || inferred.id,'unknown') AS computer_id,
           COALESCE(h.name,left(inferred.id,12),'Host identity unavailable') AS computer_name,
           COALESCE(h.platform,'unknown') AS platform,
           CASE WHEN h.name IS NOT NULL THEN 'reported' ELSE 'derived' END AS name_source,
           CASE WHEN m.generation = b.machine_generation THEN s.last_seen END AS last_seen,
           issuer.created_at AS started_at,
           COALESCE(NULLIF(left(s.details->>'label',128),''),
                    NULLIF(left(s.details->>'native_conversation_title',128),''),
                    initcap(left(s.provider,64)) || ' · ' || left(s.id,8)) AS label,
           CASE WHEN lower(s.provider) IN ('codex','claude','gemini') THEN lower(s.provider) ELSE 'other' END AS provider,
           NULLIF(left(s.details->>'model',128),'') AS model,
           sr.statement - 'session_revision' AS stated_role
    FROM checklist.projects p
    JOIN checklist.session_projects sp ON sp.project_id=p.id AND sp.status='active'
    JOIN checklist.sessions s ON s.id=sp.session_id
    JOIN checklist.issuer_bindings issuer ON issuer.id=s.id AND issuer.kind='agent_session'
        AND issuer.generation=s.authorization_generation AND issuer.revoked_at IS NULL
    LEFT JOIN checklist.roster_session_roles sr ON sr.session_id=s.id
    LEFT JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
    LEFT JOIN checklist.identity_machines machine ON machine.issuer_id=s.machine_id AND b.session_id IS NOT NULL
    LEFT JOIN checklist.issuer_bindings m ON m.id=machine.issuer_id AND m.kind='machine'
        AND m.revoked_at IS NULL AND m.id<>'unknown'
    LEFT JOIN checklist.roster_physical_hosts h ON h.computer_id=machine.physical_host_id AND m.id IS NOT NULL
    -- An old attestor can anchor a stable label across key rotation. Its
    -- provider and approved workspace do not identify the physical host.
    LEFT JOIN LATERAL (
        SELECT encode(sha256(convert_to('checklist:roster:attested-computer:v1','UTF8') || k.fingerprint),'hex') AS id
        FROM checklist.issuer_keys k
        WHERE k.issuer_id=m.id AND k.purpose='machine_attestation' AND h.computer_id IS NULL
        ORDER BY k.generation LIMIT 1
    ) inferred ON true
    WHERE p.id=ANY($1::text[]) AND ($2::text IS NULL OR s.id=$2 COLLATE "C")
      AND s.state IN ('active','connected','current') AND s.ended_at IS NULL
), active_tickets AS (
    SELECT t.project_id,t.id,t.key,t.title,t.active_attempt_id,st.name AS status
    FROM checklist.tickets t
    JOIN checklist.statuses st ON st.project_id=t.project_id AND st.id=t.status_id
    WHERE t.active_attempt_id IS NOT NULL
      AND t.project_id IN (SELECT project_id FROM session_base)
      AND NOT (t.archived OR t.trashed OR t.purged)
      AND st.category NOT IN ('done','completed','canceled','cancelled')
), current_claims AS (
    SELECT a.project_id,a.id,a.task_id,a.session_id,a.principal,a.authorization_generation,
           a.phase,a.started_at
    FROM active_tickets t
    JOIN checklist.attempts a ON (a.project_id,a.task_id,a.id)=(t.project_id,t.id,t.active_attempt_id)
    JOIN checklist.installation i ON (i.incarnation,i.authority_epoch)=(a.authority_incarnation,a.authority_epoch)
    WHERE a.state='active' AND a.ended_at IS NULL AND a.phase IN ('implementation','review') AND a.parent_attempt_id IS NULL
    UNION ALL
    SELECT a.project_id,a.id,a.task_id,a.session_id,a.principal,a.authorization_generation,
           a.phase,a.started_at
    FROM current_claims parent
    JOIN checklist.attempts a ON (a.project_id,a.task_id,a.parent_attempt_id)=(parent.project_id,parent.task_id,parent.id)
    JOIN checklist.installation i ON (i.incarnation,i.authority_epoch)=(a.authority_incarnation,a.authority_epoch)
    WHERE a.state='active' AND a.ended_at IS NULL AND a.phase IN ('implementation','review')
), ticket_work AS (
    SELECT DISTINCT ON (s.project_id,s.session_id,t.id)
           s.project_id,s.session_id,'ticket' AS kind,t.id,t.key,t.title,t.status,
           CASE a.phase WHEN 'implementation' THEN 'implementer' ELSE 'reviewer' END AS role,
           ar.statement - 'session_revision' AS stated_role,a.started_at AS since
    FROM session_base s
    JOIN current_claims a ON a.project_id=s.project_id AND a.session_id=s.session_id
        AND a.principal=s.principal AND a.authorization_generation=s.authorization_generation
    JOIN active_tickets t ON t.project_id=a.project_id AND t.id=a.task_id
    LEFT JOIN checklist.roster_attempt_roles ar ON (ar.project_id,ar.attempt_id)=(a.project_id,a.id)
    ORDER BY s.project_id,s.session_id,t.id,a.started_at DESC NULLS LAST,a.id
), work AS (
    SELECT * FROM ticket_work
    UNION ALL
    SELECT s.project_id,s.session_id,'triage',t.id,t.name,t.name,'orchestrating','orchestrator',
           os.statement - 'session_revision',o.started_at
    FROM session_base s
    JOIN checklist.triage_orchestrations o ON o.project_id=s.project_id AND o.session_id=s.session_id
        AND o.authorization_generation=s.authorization_generation
    JOIN checklist.triages t ON t.project_id=o.project_id AND t.id=o.triage_id
    LEFT JOIN checklist.roster_orchestration_roles os ON (os.project_id,os.orchestration_id)=(o.project_id,o.id)
    WHERE o.ended_at IS NULL AND o.state='active' AND NOT t.archived
      AND COALESCE(o.details->'binding_generation',to_jsonb(o.authorization_generation))=to_jsonb(o.authorization_generation)
), work_arrays AS (
    SELECT session_id,CASE WHEN $2::text IS NULL THEN project_id END AS project_id,
           jsonb_agg(jsonb_build_object('kind',kind,'id',id,'key',key,'title',title,
               'status',status,'role',role,'stated_role',stated_role,
               'since',to_char(since AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'))
               ORDER BY since DESC NULLS LAST,kind,id,project_id) AS items
    FROM work GROUP BY session_id,CASE WHEN $2::text IS NULL THEN project_id END
), agent_rows AS (
    SELECT s.*,w.items,
           (w.items IS NOT NULL OR COALESCE(s.last_seen BETWEEN
              statement_timestamp()-interval '2 hours' AND statement_timestamp(),false)) AS active
    FROM session_base s
    LEFT JOIN work_arrays w ON w.session_id=s.session_id AND ($2::text IS NOT NULL OR w.project_id=s.project_id)
), agent_projection AS (
    SELECT a.*,
           jsonb_build_object('computer_id',computer_id,'name',computer_name,
             'platform',platform,'name_source',name_source) AS computer,
           jsonb_build_object('session_id',session_id,'label',label,'provider',provider,'model',model,
             'state',CASE WHEN active THEN 'active' ELSE 'quiet' END,
             'started_at',to_char(started_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
             'last_seen',to_char(last_seen AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
             'stated_role',stated_role,'work',COALESCE(items,'[]'::jsonb)) AS agent
    FROM agent_rows a
)
