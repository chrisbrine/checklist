INSERT INTO checklist.sessions (id,revision,provider,authorization_generation,state,details)
VALUES ('portable-session',1,'codex',9,'ended','{"display_name":"Fixture worker","role":"worker","profile_id":"portable-profile","native_endpoint":"private-session-field","workspace":"private-workspace-binding"}'),
       ('out-of-scope-session',1,'codex',1,'ended','{"profile_id":"out-of-scope-profile"}');
INSERT INTO checklist.session_projects (project_id,session_id,generation,status,inbox_ordinal)
VALUES ('project-identity','portable-session',1,'active',0), ('other-project','portable-session',1,'active',1),
       ('other-project','out-of-scope-session',1,'active',0);
INSERT INTO checklist.internal_receipts (id,project_id,family,revision,details)
VALUES ('portable-profile',NULL,'legacy_profile',1,'{"display_name":"Portable identity","provider":"codex"}'),
       ('out-of-scope-profile',NULL,'legacy_profile',1,'{"display_name":"Out of scope"}');
INSERT INTO checklist.workflow_records (id,project_id,task_id,family,revision,parent_id,state,created_at,details)
SELECT 'portable-link',project_id,id,'task_session',1,'portable-session','linked',now(),'{"purpose":"context","session_authorization_generation":"9"}'
FROM checklist.tickets WHERE project_id='project-identity';
INSERT INTO checklist.triages (project_id,id,key,revision,name)
VALUES ('project-identity','portable-triage','DEST-T9',3,'Portable triage');
INSERT INTO checklist.triage_memberships (project_id,id,revision,triage_id,task_id,joined_at,exited_at,exit_id,exit_reason,actor,details)
SELECT project_id,'portable-interval',2,'portable-triage',id,now(),now(),'portable-exit','removed','fixture-actor',
  '{"triage_key":"DEST-T9","membership_snapshot":{"label":"Prior membership"},"exit":{"triage_revision":3,"previous_membership":{"label":"Prior membership"}}}'
FROM checklist.tickets WHERE project_id='project-identity';

INSERT INTO checklist.payloads (id,bytes,sha256,part_count)
SELECT 'ab000000-0000-4000-8000-000000000001'::uuid,octet_length(data),sha256(data),1
FROM (SELECT convert_to('{"summary":"Detached evidence"}','UTF8') data) body;
INSERT INTO checklist.payload_parts (payload_id,ordinal,data)
VALUES ('ab000000-0000-4000-8000-000000000001',0,convert_to('{"summary":"Detached evidence"}','UTF8'));
INSERT INTO checklist.manifests (project_id,id,revision,task_id,digest,acceptance_revision,created_at,payload_id)
SELECT project_id,'portable-manifest',1,id,decode(repeat('aa',32),'hex'),1,now(),'ab000000-0000-4000-8000-000000000001'
FROM checklist.tickets WHERE project_id='project-identity';
INSERT INTO checklist.manifest_contributors (project_id,manifest_id,ordinal,principal,session_id,snapshot)
VALUES ('project-identity','portable-manifest',0,'fixture-contributor','portable-session','{"execution_domain":"private-owner-proof"}');

INSERT INTO checklist.attachments (project_id,id,revision,name,mode,availability,sha256,size)
VALUES ('project-identity','portable-attachment',1,'Fixture original','managed','original_missing',decode(repeat('bb',32),'hex'),10);
INSERT INTO checklist.storage_jobs (id,project_id,revision,kind,state,details)
VALUES ('portable-owner','project-identity',1,'media_attachment_owner','active','{"owner_kind":"media_intake"}'),
       ('portable-import','project-identity',1,'attachment_import','prepared','{"attachment_owner_id":"portable-owner","attachment_owner_kind":"media_intake"}'),
       ('nonportable-job','project-identity',1,'attachment_import','prepared','{}');
INSERT INTO checklist.storage_holds (id,project_id,attachment_id,revision,owner_reference_id,kind,state,details)
VALUES ('portable-hold','project-identity','portable-attachment',1,'portable-owner','media_reference','active',
        jsonb_build_object('owner_kind','media_intake','sha256',repeat('bb',32),'size',10)),
       ('nonportable-hold','project-identity','portable-attachment',1,'portable-owner','reader','active','{}');
WITH body AS (
    SELECT convert_to('{"title":"Local review","signature":"legacy:media","record_references":[{"id":"portable-owner","type":"storage_job"},{"id":"portable-hold","type":"storage_hold"}]}','UTF8') data
), detached AS (
    INSERT INTO checklist.payloads (id,bytes,sha256,part_count)
    SELECT 'ab000000-0000-4000-8000-000000000002'::uuid,octet_length(data),sha256(data),1 FROM body
    RETURNING id
)
INSERT INTO checklist.payload_parts (payload_id,ordinal,data)
SELECT id,0,data FROM detached,body;
INSERT INTO checklist.media_records (id,project_id,revision,family,authored_at,details,payload_id)
VALUES ('portable-media','project-identity',1,'media_review_type','2026-01-02T03:04:05Z','{"title":"Local review"}','ab000000-0000-4000-8000-000000000002');
