INSERT INTO checklist.projects
  (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,
   context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number,details)
VALUES ('source-smoke',1,'Synthetic census','SC','allowed',1,1,1,1,1,1,1,1,'{"icon_asset":{"fixture":true}}');
INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
VALUES ('source-smoke','active',1,'Active','active',0);
INSERT INTO checklist.epics(project_id,id,key,revision,name)
VALUES ('source-smoke','epic','SC-E-1',1,'Synthetic Epic');
INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
VALUES ('source-smoke','ticket','SC-1',1,'epic','active','Synthetic ticket','work','ready');

INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size)
SELECT 'source-smoke',id,1,'ticket','Synthetic attachment','managed',availability,decode(repeat('ab',32),'hex'),1
FROM (VALUES ('a-linked','available'),('a-missing','available'),('a-filtered','original_cleaned'),
  ('a-ambiguous','original_missing'),('a-retained-loss','original_missing'),
  ('a-noncurrent-object','available')) AS a(id,availability);
UPDATE checklist.attachments
SET details=jsonb_build_object('original_loss',jsonb_build_object('found_at','2026-12-04T00:00:00Z',
    'last_known_sha256',repeat('ab',32),'last_known_size',1))
WHERE project_id='source-smoke' AND id IN ('a-ambiguous','a-retained-loss');

INSERT INTO checklist.objects
 (id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,object_key,
  display_name,size,sha256,state,created_at,updated_at)
SELECT ('00000000-0000-0000-0000-'||lpad(n::text,12,'0'))::uuid,gen_random_uuid(),'source-smoke',
       CASE WHEN n<>3 THEN 'ticket' END,kind,1,1,'synthetic-managed',
       format('projects/source-smoke/%s/%s/00000000-0000-0000-0000-%s/v1/file',
         CASE WHEN n=3 THEN 'shared' ELSE 'tickets/ticket' END,kind,lpad(n::text,12,'0')),
       'file',1,decode(repeat('ab',32),'hex'),state,statement_timestamp(),statement_timestamp()
FROM (VALUES (1,'attachment','available'),(2,'attachment','available'),(3,'project_icon','available'),
  (4,'source_capture','available'),(5,'source_capture','available'),(6,'attachment_import','missing'),
  (7,'source_capture','available'),(8,'attachment','uploaded'),(9,'attachment','available')) obj(n,kind,state);
INSERT INTO checklist.workflow_records (id,project_id,task_id,family,revision,state,details)
VALUES
 ('00000000-0000-0000-0000-000000000004','source-smoke','ticket','source_capture',1,'complete',
  '{"archive_object_id":"00000000-0000-0000-0000-000000000004"}'),
 ('capture-missing','source-smoke','ticket','source_capture',1,'complete','{"files":[]}'),
 ('capture-via-manifest','source-smoke','ticket','source_capture',1,'complete','{"files":[]}'),
 ('execution-fixture','source-smoke','ticket','source_execution',1,'passed','{"output_sha256":"synthetic"}'),
 ('stopped-unverified','source-smoke','ticket','source_execution',1,'failed',
  '{"output_sha256":"synthetic","process_stop_unverified":true}');
INSERT INTO checklist.manifests(project_id,id,task_id,revision,digest,acceptance_revision,created_at)
VALUES ('source-smoke','manifest-fixture','ticket',1,decode(repeat('ab',32),'hex'),1,statement_timestamp());

INSERT INTO checklist.storage_jobs(id,project_id,task_id,revision,kind,state)
VALUES ('import-final','source-smoke','ticket',1,'attachment_import','finalized'),
       ('import-unlinked','source-smoke','ticket',1,'attachment_import','finalized');

INSERT INTO checklist.object_references(object_id,project_id,ticket_id,ref_kind,ref_id,representation,active)
SELECT ('00000000-0000-0000-0000-'||lpad(n::text,12,'0'))::uuid,'source-smoke',
       CASE WHEN n<>3 THEN 'ticket' END,kind,id,rep,active
FROM (VALUES
 (1,'attachment','a-linked','original',true),
 (2,'attachment','a-linked','preview',true),
 (1,'attachment','a-ambiguous','original',true),
 (2,'attachment','a-ambiguous','original',true),
 (8,'attachment','a-noncurrent-object','original',true),
 (9,'attachment','a-linked','archived-preview',false),
 (3,'project','source-smoke','icon',true),
 (3,'project_icon','source-smoke','icon',true),
 (4,'source_capture','00000000-0000-0000-0000-000000000004','archive',true),
 (5,'manifest','manifest-fixture','capture-via-manifest:first',true),
 (5,'manifest','manifest-fixture','capture-via-manifest:second',true),
 (6,'storage_job','import-final','final:original',true),
 (6,'attachment_import','import-final','final:original',true),
 (7,'source_execution','execution-fixture','output',true),
 (7,'source_execution','stopped-unverified','output',true)
) refs(n,kind,id,rep,active);
