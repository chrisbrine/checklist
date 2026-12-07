WITH RECURSIVE requested AS (
    SELECT kind, target,
        CASE WHEN role IS NOT NULL THEN jsonb_build_object(
            'role',role,'note',note,'session_revision',$2::bigint+1,
            'stated_at',to_char(statement_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"')) END AS statement
    FROM jsonb_to_recordset($6::jsonb) AS r(kind text,target text,role text,note text)
), current_claims AS (
    SELECT a.id,a.task_id,a.session_id,a.principal,a.authorization_generation
    FROM requested r
    JOIN checklist.tickets t ON t.project_id=$4 AND t.id=r.target AND r.kind='ticket'
    JOIN checklist.statuses st ON (st.project_id,st.id)=(t.project_id,t.status_id)
    JOIN checklist.attempts a ON (a.project_id,a.task_id,a.id)=(t.project_id,t.id,t.active_attempt_id)
    WHERE NOT t.archived AND NOT t.trashed AND NOT t.purged
        AND st.category NOT IN ('done','completed','canceled','cancelled')
        AND a.parent_attempt_id IS NULL AND a.state='active' AND a.ended_at IS NULL
        AND a.phase IN ('implementation','review') AND a.authority_incarnation=$7 AND a.authority_epoch=$8
    UNION
    SELECT child.id,child.task_id,child.session_id,child.principal,child.authorization_generation
    FROM current_claims parent
    JOIN checklist.attempts child ON child.project_id=$4 AND child.task_id=parent.task_id
        AND child.parent_attempt_id=parent.id
    WHERE child.state='active' AND child.ended_at IS NULL AND child.phase IN ('implementation','review')
        AND child.authority_incarnation=$7 AND child.authority_epoch=$8
), eligible_tickets AS (
    SELECT a.id,r.target,r.statement
    FROM requested r JOIN current_claims a ON r.kind='ticket' AND a.task_id=r.target
    WHERE a.session_id=$1 AND a.authorization_generation=$3 AND a.principal=$9
), eligible_triages AS (
    SELECT o.id,r.target,r.statement
    FROM requested r
    JOIN checklist.triages t ON t.project_id=$4 AND t.id=r.target AND r.kind='triage'
    JOIN checklist.triage_orchestrations o ON (o.project_id,o.triage_id)=(t.project_id,t.id)
    WHERE NOT t.archived AND o.session_id=$1 AND o.authorization_generation=$3
        AND o.state='active' AND o.ended_at IS NULL
        AND coalesce(o.details->'binding_generation',to_jsonb(o.authorization_generation))=to_jsonb(o.authorization_generation)
), refused AS (
    SELECT FROM requested r WHERE
        (r.kind='ticket' AND NOT EXISTS (SELECT FROM eligible_tickets a WHERE a.target=r.target)) OR
        (r.kind='triage' AND NOT EXISTS (SELECT FROM eligible_triages o WHERE o.target=r.target))
), changed_session AS (
    UPDATE checklist.sessions s SET revision=s.revision+1,last_seen=statement_timestamp(),
        details=s.details || jsonb_strip_nulls(jsonb_build_object('observation',$5::jsonb))
    FROM checklist.session_projects sp
    WHERE s.id=$1 AND s.revision=$2 AND s.authorization_generation=$3
        AND s.state='active' AND s.ended_at IS NULL AND sp.project_id=$4
        AND sp.session_id=s.id AND sp.generation=$3 AND sp.status='active'
        AND NOT EXISTS (SELECT FROM refused)
    RETURNING s.id,jsonb_strip_nulls(jsonb_build_object('id',s.id,'project_id',sp.project_id,
        'revision',s.revision,'label',s.details->>'label','provider',s.provider,
        'state',s.state,'last_seen',s.last_seen,'authorization_generation',s.authorization_generation::text)) AS body
), set_session_role AS (
    INSERT INTO checklist.roster_session_roles(session_id,statement)
    SELECT c.id,r.statement FROM changed_session c, requested r
    WHERE r.kind='session' AND r.statement IS NOT NULL
    ON CONFLICT (session_id) DO UPDATE SET statement=excluded.statement
), clear_session_role AS (
    DELETE FROM checklist.roster_session_roles s USING changed_session c, requested r
    WHERE s.session_id=c.id AND r.kind='session' AND r.statement IS NULL
), set_attempt_roles AS (
    INSERT INTO checklist.roster_attempt_roles(project_id,attempt_id,statement)
    SELECT $4,e.id,e.statement FROM eligible_tickets e, changed_session
    WHERE e.statement IS NOT NULL
    ON CONFLICT (project_id,attempt_id) DO UPDATE SET statement=excluded.statement
), clear_attempt_roles AS (
    DELETE FROM checklist.roster_attempt_roles a USING eligible_tickets e, changed_session
    WHERE (a.project_id,a.attempt_id)=($4,e.id) AND e.statement IS NULL
), set_orchestration_roles AS (
    INSERT INTO checklist.roster_orchestration_roles(project_id,orchestration_id,statement)
    SELECT $4,e.id,e.statement FROM eligible_triages e, changed_session
    WHERE e.statement IS NOT NULL
    ON CONFLICT (project_id,orchestration_id) DO UPDATE SET statement=excluded.statement
), clear_orchestration_roles AS (
    DELETE FROM checklist.roster_orchestration_roles o USING eligible_triages e, changed_session
    WHERE (o.project_id,o.orchestration_id)=($4,e.id) AND e.statement IS NULL
)
SELECT (SELECT body FROM changed_session), EXISTS (SELECT FROM refused)
