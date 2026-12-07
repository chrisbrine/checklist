INSERT INTO checklist.epics(project_id,id,key,revision,name)
SELECT project_id,'affected-epic','ID-E1',1,'Epic'
FROM (VALUES ('project-identity'),('other-project')) p(project_id);

INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
SELECT project_id,'affected-status',1,'Queued','queued',1
FROM (VALUES ('project-identity'),('other-project')) p(project_id);

INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
SELECT project_id,'affected-ticket','ID-1',1,'affected-epic','affected-status','Ticket','ready'
FROM (VALUES ('project-identity'),('other-project')) p(project_id);

INSERT INTO checklist.human_requests(
    project_id,id,revision,task_id,requester_kind,requester_label,form_revision,blocking,state,
    created_at,updated_at,form,target_digest
)
VALUES
    ('project-identity','affected-request',1,'affected-ticket','system','fixture',1,true,'answered',
     '2026-12-01 00:00:00+00','2026-12-01 00:00:00+00','{}',sha256('first'::bytea)),
    ('other-project','foreign-request',1,'affected-ticket','system','fixture',1,true,'open',
     '2026-12-01 00:00:00+00','2026-12-01 00:00:00+00','{}',sha256('first'::bytea));

INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,created_at,payload)
VALUES('project-identity','affected-response','affected-request',1,1,'legacy_human','2026-12-01 00:00:00+00','{}');

INSERT INTO checklist.messages(
    project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at,details
)
VALUES ('project-identity','affected-note',1,'affected-ticket','human','owner','legacy_human','note','all',
        'Fixture note','2026-12-01 00:00:00+00',
        '{"human_request_id":"affected-request","human_response_id":"affected-response","form_revision":1}');

INSERT INTO checklist.objects(
    id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,bucket_role,
    object_key,display_name,size,sha256,state,created_at,updated_at
)
SELECT id::uuid,id::uuid,project_id,'affected-ticket','attachment',1,1,'fixture-managed','managed',
    path,'Fixture',length(body::bytea),sha256(body::bytea),'available','2026-12-01 00:00:00+00','2026-12-01 00:00:00+00'
FROM (VALUES
    ('00000000-0000-4000-8000-000000000191','project-identity','fixture-first','first'),
    ('00000000-0000-4000-8000-000000000192','other-project','fixture-other','other')
) o(id,project_id,path,body);

INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active,linked_at)
VALUES
    ('00000000-0000-4000-8000-000000000191','request_response','affected-response','original',
     'project-identity','affected-ticket',false,'2026-12-01 00:00:00+00'),
    ('00000000-0000-4000-8000-000000000192','request','foreign-request','original',
     'other-project','affected-ticket',false,'2026-12-01 00:00:00+00');

INSERT INTO checklist.backup_generations(id,revision,state,created_at)
VALUES('00000000-0000-4000-8000-000000000193',1,'incomplete','2026-12-02 00:00:00+00');

INSERT INTO checklist.backup_capture_barriers(backup_id,state)
VALUES('00000000-0000-4000-8000-000000000193','aborted');

INSERT INTO checklist.backup_capture_locators(backup_id,object_id,size,sha256,locator,dispatch_at,released_at)
SELECT '00000000-0000-4000-8000-000000000193',id,size,sha256,
    jsonb_build_object('bucket',bucket,'key',object_key),'2026-12-02 00:00:00+00','2026-12-02 00:00:01+00'
FROM checklist.objects
WHERE id='00000000-0000-4000-8000-000000000191';
