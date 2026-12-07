UPDATE checklist.issuer_bindings SET display_label = CASE id
    WHEN 'machine-fixture' THEN 'Primary issuer'
    WHEN 'roster-secondary' THEN 'Secondary issuer'
    WHEN 'roster-cohost' THEN 'Different issuer on primary host'
    WHEN 'roster-legacy' THEN 'Legacy issuer' ELSE 'Unlinked issuer' END
WHERE id IN ('machine-fixture', 'roster-secondary', 'roster-cohost', 'roster-legacy', 'roster-empty');

UPDATE checklist.issuer_bindings i SET created_at='2026-11-30T06:10:11-04:00'
FROM roster_fixture_sessions f WHERE f.name='working' AND i.id=f.id;
UPDATE checklist.issuer_bindings i SET revoked_at=statement_timestamp()
FROM roster_fixture_sessions f WHERE (f.name,i.id)=('revoked',f.id);

UPDATE checklist.sessions s SET
    state=d.state, last_seen=statement_timestamp()-make_interval(mins=>d.minutes_ago),
    ended_at=CASE d.state WHEN 'ended' THEN statement_timestamp() END,
    details=jsonb_strip_nulls(jsonb_build_object('label',d.label,'model',d.model))
FROM roster_fixture_sessions f JOIN (VALUES
    ('working','active',180,'Charlie','Fixture model'),
    ('orchestrator','active',240,'Beta',NULL),
    ('recent-a','active',15,'Echo',NULL),
    ('recent-z','active',119,'Echo',NULL),
    ('quiet','active',121,'Aardvark',NULL),
    ('ended','ended',1,'Ended',NULL),
    ('revoked','active',1,'Revoked',NULL),
    ('closed','closed',1,'Closed',NULL),
    ('secondary','active',30,'Secondary',NULL),
    ('cohost','active',6,'Able',NULL),
    ('legacy','active',200,'Legacy agent',NULL)
) AS d(name,state,minutes_ago,label,model) USING (name) WHERE s.id=f.id;

UPDATE checklist.projects SET name='Shared Project Name' WHERE id IN ('project-identity','other-project');
INSERT INTO checklist.projects (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,
    settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
VALUES ('quiet-project',1,'A Quiet Project','Q','owner_only',1,1,1,1,30,1,1,1);
INSERT INTO checklist.project_removal_fences (project_id) VALUES ('quiet-project');
INSERT INTO checklist.project_work_fences (project_id) SELECT id FROM checklist.projects;

INSERT INTO checklist.issuer_bindings (id,principal,kind,generation,created_at)
VALUES ('roster-unknown','roster-unknown','agent_session',1,'2026-11-30T11:10:11Z');
INSERT INTO checklist.sessions (id,revision,principal,provider,authorization_generation,state,last_seen,details)
VALUES ('roster-unknown',1,'roster-unknown','synthetic',1,'active',statement_timestamp(),'{"label":"Unknown host"}');
INSERT INTO checklist.session_projects (project_id,session_id,generation,status,inbox_ordinal)
VALUES ('project-identity','roster-unknown',1,'active',0),('quiet-project','roster-unknown',4,'active',1);
INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
VALUES ('project-identity','roster-unknown',1,'[]'),('quiet-project','roster-unknown',1,'[]');

INSERT INTO checklist.session_projects (project_id,session_id,generation,status,inbox_ordinal)
SELECT 'other-project',f.id,3,'active',1 FROM roster_fixture_sessions f WHERE f.name IN ('orchestrator','working');
INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
SELECT 'other-project',f.id,1,'[]' FROM roster_fixture_sessions f WHERE f.name IN ('orchestrator','working');
INSERT INTO checklist.session_projects (project_id,session_id,generation,status,inbox_ordinal)
SELECT 'other-project',f.id,2,'fenced',1 FROM roster_fixture_sessions f WHERE f.name='recent-a';

INSERT INTO checklist.epics (project_id,id,key,revision,name)
SELECT id,'epic','ID-E1',1,'Synthetic work' FROM checklist.projects WHERE id<>'quiet-project';
INSERT INTO checklist.statuses (project_id,id,revision,name,category,sort_order)
SELECT p.id, lower(s.name),1,s.name,lower(s.name),s.position FROM checklist.projects p
CROSS JOIN unnest(ARRAY['Active','Review','Done','Canceled']) WITH ORDINALITY s(name,position)
WHERE p.id<>'quiet-project';

INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,status_id,title,readiness)
VALUES ('project-identity','implementation','ID-1',1,'epic','active','Implement change','ready'),
    ('project-identity','review','ID-2',1,'epic','review','Review independently','ready'),
    ('project-identity','completed','ID-3',1,'epic','done','Completed claim','ready'),
    ('project-identity','canceled','ID-4',1,'epic','canceled','Canceled claim','ready'),
    ('project-identity','stale-generation','ID-5',1,'epic','active','Stale claim','ready'),
    ('project-identity','stale-epoch','ID-6',1,'epic','active','Old authority','ready'),
    ('other-project','other-claim','ID-1',1,'epic','active','Other project work','ready');

INSERT INTO checklist.attempts (project_id,id,revision,task_id,session_id,principal,phase,state,
    authorization_generation,started_at,authority_incarnation,authority_epoch)
SELECT t.project_id,'claim-'||t.id,1,t.id,s.id,s.principal,
    CASE t.id WHEN 'review' THEN 'review' ELSE 'implementation' END,'active',
    CASE t.id WHEN 'stale-generation' THEN 2 ELSE 1 END,
    statement_timestamp()-make_interval(mins=>CASE t.id WHEN 'review' THEN 45
        WHEN 'implementation' THEN 80 WHEN 'other-claim' THEN 110 ELSE 25 END),
    CASE t.id WHEN 'stale-epoch' THEN '99999999-9999-9999-9999-999999999999'::uuid ELSE x.incarnation END,
    x.authority_epoch
FROM checklist.tickets t CROSS JOIN checklist.installation x
JOIN roster_fixture_sessions f ON f.name='working' JOIN checklist.sessions s ON s.id=f.id;
UPDATE checklist.tickets t SET active_attempt_id='claim-'||t.id;

INSERT INTO checklist.roster_session_roles (session_id,statement)
SELECT f.id,'{"role":"planner","note":"Planning today''s work","stated_at":"2026-12-01T10:11:12Z","session_revision":1}'
FROM roster_fixture_sessions f WHERE f.name='working';
INSERT INTO checklist.roster_attempt_roles (project_id,attempt_id,statement)
VALUES ('project-identity','claim-review',
    '{"role":"tester","note":"Checking the review fixture","stated_at":"2026-12-01T10:11:12Z","session_revision":1}');

INSERT INTO checklist.triages (project_id,id,key,revision,name)
VALUES ('project-identity','plan','ID-T1',1,'Planning round');
INSERT INTO checklist.triage_orchestrations (project_id,id,revision,triage_id,session_id,authorization_generation,
    state,started_at)
SELECT 'project-identity','live-orchestration',1,'plan',f.id,1,'active',statement_timestamp()-interval '100 minutes'
FROM roster_fixture_sessions f WHERE f.name='orchestrator';
INSERT INTO checklist.roster_orchestration_roles (project_id,orchestration_id,statement)
VALUES ('project-identity','live-orchestration',
    '{"role":"other","note":"Holding the plan open","stated_at":"2026-12-01T10:11:12Z","session_revision":1}');

INSERT INTO checklist.messages (project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,
    body,created_at,pickup_pending)
VALUES ('project-identity','scoped-note',1,'implementation','system','system','system','note','all',
        'Synthetic note in selected project',statement_timestamp(),false),
    ('other-project','other-note',1,'other-claim','system','system','system','note','all',
        'Synthetic note from other project',statement_timestamp(),false);
INSERT INTO checklist.deliveries (project_id,id,revision,message_id,recipient_session_id,recipient_generation,state,
    external_outcome,created_at)
SELECT m.project_id,'copy-'||m.id,1,m.id,f.id,1,'queued','never_dispatched',statement_timestamp()
FROM checklist.messages m CROSS JOIN roster_fixture_sessions f WHERE f.name='working';
