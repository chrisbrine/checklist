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
    SELECT session_id,
