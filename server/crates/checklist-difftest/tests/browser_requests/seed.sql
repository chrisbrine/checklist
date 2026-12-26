INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state,details)
 VALUES ('painter',1,'codex',1,'active','{"label":"Painter"}');
INSERT INTO checklist.session_projects(project_id,session_id,generation,status,inbox_ordinal)
 VALUES ('project-identity','painter',1,'active',0);
INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,
         effective_audience,body,created_at,details)
 SELECT 'project-identity','notice'||i,1,'ticket-cache-1','owner','owner','legacy_human','note','all','vermilion',now(),
    jsonb_build_object('human_request_id','r','human_response_id','a'||i,'form_revision',301)
 FROM generate_series(1,2) i;
INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,recipient_generation,
         state,created_at,external_outcome)
 VALUES ('project-identity','d',1,'notice1','painter',1,'queued',now(),'never_dispatched');
INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size)
 VALUES ('project-identity','image',2,'ticket-cache-1','Image','managed','available',decode(repeat('ab',32),'hex'),10);
INSERT INTO checklist.objects (id,object_series_id,project_id,ticket_id,kind,revision,
    object_version,bucket,object_key,provider_version,display_name,size,sha256,state,created_at,updated_at)
 VALUES ('5373bda3-9137-4200-a2f6-bbfaaae44f31','5373bda3-9137-4200-a2f6-bbfaaae44f31',
 'project-identity','ticket-cache-1','attachment',1,1,'checklist-managed','recorded-file',
 NULL,'paint.png',10,decode(repeat('ab',32),'hex'),'available',now(),now());
INSERT INTO checklist.object_references (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
 VALUES ('5373bda3-9137-4200-a2f6-bbfaaae44f31','attachment','image','original','project-identity','ticket-cache-1',true);
UPDATE checklist.human_requests SET requester_kind='worker',requester_session_id='painter',requester_generation=1
 WHERE id='r';
