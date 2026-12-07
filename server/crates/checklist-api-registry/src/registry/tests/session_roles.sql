INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
VALUES ('core-a-project','role-active',1,'Active','active',0);

INSERT INTO checklist.epics(project_id,id,key,revision,name)
VALUES ('core-a-project','role-epic','CORE-E1',1,'Roles fixture');

INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
VALUES ('core-a-project','role-ticket','CORE-1',1,'role-epic','role-active','Owned ticket','work','ready'),
       ('core-a-project','foreign-ticket','CORE-2',1,'role-epic','role-active','Foreign ticket','work','ready'),
       ('core-a-project','delegated-ticket','CORE-3',1,'role-epic','role-active','Delegated ticket','work','ready'),
       ('core-a-project','stale-epoch-ticket','CORE-4',1,'role-epic','role-active','Older epoch ticket','work','ready'),
       ('core-a-project','stale-generation-ticket','CORE-5',1,'role-epic','role-active','Older generation ticket','work','ready');

INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,
    authorization_generation,token_verifier,token_epoch,authority_incarnation,authority_epoch)
SELECT 'core-a-project',v.id,1,v.ticket,v.session_id,v.session_id,'implementation','active',v.generation,
    decode(repeat('ab',32),'hex'),1,i.incarnation,i.authority_epoch+v.epoch_offset
FROM checklist.installation i CROSS JOIN (VALUES
    ('role-claim','role-ticket','core-a-worker',1,0),('foreign-claim','foreign-ticket','core-a-reviewer',1,0),
    ('delegated-root','delegated-ticket','core-a-reviewer',1,0),
    ('stale-epoch-claim','stale-epoch-ticket','core-a-worker',1,1),
    ('stale-generation-claim','stale-generation-ticket','core-a-worker',2,0)
) AS v(id,ticket,session_id,generation,epoch_offset);

UPDATE checklist.tickets t SET active_attempt_id=a.id FROM checklist.attempts a
WHERE (a.project_id,a.task_id)=(t.project_id,t.id) AND t.project_id='core-a-project';

INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,
    authorization_generation,token_epoch,parent_attempt_id,authority_incarnation,authority_epoch)
SELECT 'core-a-project','delegated-child',1,'delegated-ticket','core-a-worker','core-a-worker',
    'implementation','active',1,1,'delegated-root',incarnation,authority_epoch FROM checklist.installation;

INSERT INTO checklist.triages(project_id,id,key,revision,name)
VALUES ('core-a-project','role-triage','CORE-T1',1,'Owned Triage'),
       ('core-a-project','foreign-triage','CORE-T2',1,'Foreign Triage');

INSERT INTO checklist.triage_orchestrations(project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at)
VALUES ('core-a-project','role-orchestration',1,'role-triage','core-a-worker',1,'active',now()),
       ('core-a-project','foreign-orchestration',1,'foreign-triage','core-a-reviewer',1,'active',now());
