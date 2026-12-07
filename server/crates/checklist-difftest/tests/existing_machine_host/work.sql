INSERT INTO checklist.project_work_fences (project_id) SELECT id FROM checklist.projects;
INSERT INTO checklist.epics (project_id,id,key,revision,name)
VALUES ('project-identity','host-check-epic','ID-E1',1,'Synthetic work');
INSERT INTO checklist.statuses (project_id,id,revision,name,category,sort_order)
VALUES ('project-identity','host-check-active',1,'Active','active',1);
INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,status_id,title,readiness)
VALUES ('project-identity','host-check-ticket','ID-1',1,'host-check-epic','host-check-active','Synthetic implementation','ready');
