INSERT INTO checklist.epics(project_id,id,key,revision,name)
SELECT id,'epic','ID-E1',1,'Fixture' FROM checklist.projects;

INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
SELECT p.id,s.kind,1,s.kind,s.kind,s.position FROM checklist.projects p
CROSS JOIN unnest(ARRAY['active','blocked','review']) WITH ORDINALITY s(kind,position);

INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
VALUES ('health-worker','worker-principal','agent_session',1,statement_timestamp()),
       ('ended-worker','ended-principal','agent_session',1,statement_timestamp());
INSERT INTO checklist.sessions(id,revision,principal,provider,authorization_generation,state,ended_at)
VALUES ('health-worker',1,'worker-principal','codex',1,'active',NULL),
       ('ended-worker',1,'ended-principal','codex',1,'ended',statement_timestamp());
INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
SELECT p.id,s.id,1,'{}' FROM checklist.projects p CROSS JOIN checklist.sessions s;

INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness,archived)
SELECT t.project_id,t.id,t.id,1,'epic',t.status,t.id,'work','ready',t.archived FROM (VALUES
    ('project-identity','working','active',false),
    ('project-identity','owner-work','active',false),
    ('project-identity','stale','active',false),
    ('project-identity','active-review','review',false),
    ('project-identity','resource-wait','active',false),
    ('project-identity','accepted-child','active',false),
    ('project-identity','ended','active',false),
    ('project-identity','fenced','active',false),
    ('project-identity','blocked','blocked',false),
    ('project-identity','archived','active',true),
    ('other-project','other-work','active',false)
) t(project_id,id,status,archived);

INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,
    authorization_generation,started_at,health_progress_at,authority_incarnation,authority_epoch,details)
SELECT t.project_id,t.id||'-attempt',1,t.id,u.id,u.principal,'implementation','active',
    CASE WHEN t.id='fenced' THEN 2 ELSE 1 END,statement_timestamp()-interval '45 minutes',
    CASE WHEN t.id IN ('working','active-review','other-work') THEN statement_timestamp()
        ELSE statement_timestamp()-interval '40 minutes' END,x.incarnation,x.authority_epoch,
    CASE WHEN t.id='resource-wait' THEN '{"waiting_for_resource":"Fixture"}'::jsonb ELSE '{}' END
FROM checklist.tickets t CROSS JOIN checklist.installation x JOIN checklist.sessions u
    ON u.id=CASE WHEN t.id='ended' THEN 'ended-worker' ELSE 'health-worker' END
WHERE t.id NOT IN ('blocked','owner-work');

INSERT INTO checklist.attempts(project_id,id,revision,task_id,principal,phase,state,
    token_verifier,started_at,health_progress_at,authority_incarnation,authority_epoch)
SELECT 'project-identity','owner-attempt',1,'owner-work','fixture-owner','implementation','active',
    sha256('fixture'),statement_timestamp(),statement_timestamp(),incarnation,authority_epoch
FROM checklist.installation;

INSERT INTO checklist.attempts(project_id,id,revision,task_id,parent_attempt_id,phase,state,
    session_id,principal,authorization_generation,started_at,ended_at,health_progress_at,authority_incarnation,authority_epoch)
SELECT 'project-identity','child-attempt',1,'accepted-child','accepted-child-attempt','implementation','released',
    'health-worker','worker-principal',1,statement_timestamp()-interval '35 minutes',
    statement_timestamp(),statement_timestamp(),incarnation,authority_epoch FROM checklist.installation;

UPDATE checklist.tickets t SET active_attempt_id=a.id FROM checklist.attempts a
WHERE (a.project_id,a.task_id)=(t.project_id,t.id) AND a.parent_attempt_id IS NULL;
