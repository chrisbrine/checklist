INSERT INTO checklist.epics(project_id,id,key,revision,name)
SELECT id,'fixture-epic','ID-E1',1,'Fixture' FROM checklist.projects;
INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
SELECT id,'queued',1,'Queued','queued',1 FROM checklist.projects;
INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
VALUES ('project-identity','workspace-ticket','ID-1',1,'fixture-epic','queued','Fixture ticket','work','ready'),
       ('other-project','foreign-ticket','ID-1',1,'fixture-epic','queued','Other ticket','work','ready');
INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
    form_revision,blocking,state,created_at,updated_at,form)
VALUES ('project-identity','workspace-file-question',1,'workspace-ticket','owner','Fixture',1,
    false,'pending',clock_timestamp(),clock_timestamp(),
    '{"title":"Fixture answer","questions":[],"file_requests":[{"id":"proposed-evidence","kind":"file","required":true}]}'),
       ('project-identity','workspace-folder-question',1,'workspace-ticket','owner','Fixture',1,
    false,'pending',clock_timestamp(),clock_timestamp(),
    '{"title":"Fixture folder","questions":[],"file_requests":[{"id":"proposed-folder","kind":"directory","required":true}]}'),
       ('project-identity','workspace-either-question',1,'workspace-ticket','owner','Fixture',1,
    false,'pending',clock_timestamp(),clock_timestamp(),
    '{"title":"Fixture either","questions":[],"file_requests":[{"id":"proposed-either","kind":"either","required":true}]}'),
       ('project-identity','workspace-stale-form-question',1,'workspace-ticket','owner','Fixture',1,
    false,'pending',clock_timestamp(),clock_timestamp(),
    '{"title":"Fixture stale form","questions":[],"file_requests":[{"id":"proposed-stale","kind":"file","required":true}]}');
INSERT INTO checklist.workflow_records(project_id,id,task_id,family,revision,state,details)
VALUES ('project-identity','retained-run','workspace-ticket','source_execution',1,'ended',
    jsonb_build_object('output_sha256',encode(sha256('fixture source output'::bytea),'hex'),
        'output_path','private fixture output','working_directory','private fixture workspace'));
