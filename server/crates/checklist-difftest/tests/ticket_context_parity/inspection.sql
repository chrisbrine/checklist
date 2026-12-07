INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size,created_at)
VALUES ('project-identity','image',1,'context-ticket','Retained original.png','managed','available',sha256('image'),5,'2026-12-05'),
       ('other-project','foreign-image',1,'context-ticket','Foreign.png','managed','available',sha256('image'),5,'2026-12-05');

INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
    object_key,display_name,size,sha256,state,created_at,updated_at)
VALUES ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b501','a9674ad9-eb5a-47a0-80e1-ce43a8412705',
    'project-identity','context-ticket','attachment',1,1,'managed','projects/project-identity/tickets/context-ticket/attachments/image/v1/Retained-original.png',
    'Retained original.png',5,sha256('image'),'available','2026-12-05','2026-12-05'),
    ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b502','a9674ad9-eb5a-47a0-80e1-ce43a8412705',
    'project-identity','context-ticket','attachment',2,2,'managed','projects/project-identity/tickets/context-ticket/attachments/image/v2/Replacement.png',
    'Replacement.png',5,sha256('image'),'available','2026-12-06','2026-12-06'),
    ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b503','a9674ad9-eb5a-47a0-80e1-ce43a8412706',
    'other-project','context-ticket','attachment',1,1,'managed','projects/other-project/tickets/context-ticket/attachments/image/v1/Foreign.png',
    'Foreign.png',5,sha256('image'),'available','2026-12-05','2026-12-05');

INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
VALUES ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b501','attachment','image','original','project-identity','context-ticket',true),
       ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b502','attachment','image','original','project-identity','context-ticket',false),
       ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b503','attachment','foreign-image','original','other-project','context-ticket',true);

INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
VALUES ('project-identity','manifest-earlier',1,'context-ticket',sha256('earlier'),1,'2026-12-05',
    jsonb_build_object('evidence',jsonb_build_object('artifact_refs',jsonb_build_array(
        jsonb_build_object('artifact_id','image','sha256',encode(sha256('image'),'hex')))))),
    ('project-identity','manifest-legacy',1,'context-ticket',sha256('legacy'),1,'2026-12-04',
    jsonb_build_object('evidence',jsonb_build_object('artifact_refs',jsonb_build_array(
        jsonb_build_object('artifact_id','image','sha256',encode(sha256('image'),'hex'),'name','Legacy filename.png'),
        jsonb_build_object('artifact_id','foreign-image','project_id','other-project','task_id','context-ticket',
            'object_version',1,'attachment_revision',1,'size',5,'sha256',encode(sha256('image'),'hex')),
        jsonb_build_object('sha256',encode(sha256('image'),'hex'),'name','Digest only.png'))))),
    ('project-identity','manifest-current',1,'context-ticket',sha256('current'),1,'2026-12-06','{}');

UPDATE checklist.tickets SET current_manifest_id='manifest-current' WHERE project_id='project-identity' AND id='context-ticket';

INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
VALUES ('project-identity','verification',1,'context-ticket','manifest-current','human_approval','human_pending','2026-12-06');

UPDATE checklist.human_requests
SET task_id='context-ticket',state='pending',form_revision=3,revision=3,
    target_attachment_id='image',target_manifest_id='manifest-current',target_digest=sha256('image'),
    details=jsonb_build_object('review_request_id','verification')
WHERE project_id='project-identity' AND id='request';
