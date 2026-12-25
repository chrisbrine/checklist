INSERT INTO checklist.project_work_fences(project_id)
SELECT id FROM checklist.projects ON CONFLICT DO NOTHING;
INSERT INTO checklist.epics(project_id,id,key,revision,name)
VALUES ('project-identity','epic','EP-1',1,'Fixture');
INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
VALUES ('project-identity','done','Done','done',1,1);
UPDATE checklist.projects SET closed_days=3,closed_purge_enabled=true,done_evidence_enabled=false;
INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
    created_at,updated_at,closed_at,close_activity_at)
SELECT 'project-identity','doomed-ticket','RT-30',1,'epic','done','Doomed','ready',at,at,at,at
FROM (SELECT clock_timestamp()-interval '40 days' AS at) aged;
INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,
    effective_audience,body,created_at)
VALUES ('project-identity','doomed-note',1,'doomed-ticket','fixture','system','historical','note',
    'all','fixture note',clock_timestamp()-interval '40 days');
