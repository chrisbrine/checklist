INSERT INTO checklist.epics(project_id,id,key,revision,name)
VALUES ('project-identity','context-epic','CTX-E1',1,'Context fixtures');

INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
VALUES ('project-identity','context-active',1,'Active','active',1),
       ('project-identity','context-queued',1,'Queued','queued',2);

INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
VALUES ('project-identity','context-bug','CTX-1',1,'context-epic','context-active','Bug','bug','ready'),
       ('project-identity','context-work','CTX-2',1,'context-epic','context-active','Work','work','ready'),
       ('project-identity','context-wait','CTX-3',1,'context-epic','context-queued','Queued','bug','ready');
