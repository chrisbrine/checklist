INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
VALUES ('notice-machine','notice-machine','machine',1,statement_timestamp()),
       ('notice-recipient','notice-peer','agent_session',1,statement_timestamp());
INSERT INTO checklist.identity_machines(issuer_id,providers) VALUES ('notice-machine','["codex"]');
INSERT INTO checklist.workspace_grants(id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
VALUES ('notice-workspace','test-project','notice-machine',1,'fixture-root',decode(repeat('ab',32),'hex'),'fixture','write');
INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
VALUES ('test-project','notice-machine',1,'notice-workspace','["session_inbox","message_send"]'),
       ('test-project','notice-recipient',1,'notice-workspace','["session_inbox"]');
UPDATE checklist.project_grants SET workspace_id='notice-workspace',
    capabilities='["session_inbox","message_send","project_settings_save"]' WHERE issuer_id='test-issuer';
INSERT INTO checklist.identity_workspace_capabilities(workspace_id,capabilities)
VALUES ('notice-workspace','["session_inbox","message_send","project_settings_save"]');
INSERT INTO checklist.sessions(id,revision,principal,machine_id,provider,authorization_generation,state)
VALUES ('test-issuer',1,'test-principal','notice-machine','codex',1,'active'),
       ('notice-recipient',1,'notice-peer','notice-machine','codex',1,'active');
INSERT INTO checklist.session_projects(project_id,session_id,workspace_id,generation,status,inbox_ordinal)
VALUES ('test-project','test-issuer','notice-workspace',1,'active',0),
       ('test-project','notice-recipient','notice-workspace',1,'active',0);
INSERT INTO checklist.identity_broker_sessions(session_id,machine_generation,workspace_id,workspace_revision,machine_grant_generation,attestation)
VALUES ('test-issuer',1,'notice-workspace',1,1,'{"roles":["worker"],"binding_scope":"fixture","capabilities":["session_inbox","message_send","project_settings_save"]}'),
       ('notice-recipient',1,'notice-workspace',1,1,'{"roles":["worker"],"binding_scope":"fixture","capabilities":["session_inbox"]}');
INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
VALUES ('test-project','active',1,'Active','active',0),('test-project','queued',1,'Queued','queued',1);
INSERT INTO checklist.epics(project_id,id,key,revision,name)
VALUES ('test-project','epic-1','E-1',1,'Synthetic Epic');
INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
SELECT 'test-project','notice-ticket-'||n,'SYN-'||n,1,'epic-1',
       CASE n WHEN 68 THEN 'queued' ELSE 'active' END,'Synthetic ticket',
       CASE n WHEN 70 THEN 'bug' ELSE 'work' END,'ready'
FROM generate_series(1,70) n ORDER BY n;
