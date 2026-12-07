INSERT INTO checklist.epics(project_id,id,key,revision,name,archived,details)
VALUES ('project-identity','archived-epic','ID-E3',1,'Matching Archived',true,'{}'),
       ('project-identity','unrelated','ID-E4',1,'Filtered out',false,'{}'),
       ('project-identity','active-1','ID-E1',1,'Matching First',false,'{"brief":"Exact brief"}'),
       ('project-identity','active-2',repeat('K',300),1,'Matching Second '||repeat('N',300),false,'{}'),
       ('other-project','active-1','ID-E1',1,'Matching First',false,'{}');

INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
VALUES ('project-identity','queued',1,'Queued','queued',1),
       ('project-identity','done',1,'Done','done',2);

INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
VALUES ('project-identity','active-ticket','ID-1',1,'active-1','queued','Open fixture','ready'),
       ('project-identity','done-ticket','ID-2',1,'active-1','done','Done fixture','ready');
