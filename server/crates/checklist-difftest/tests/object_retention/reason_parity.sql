-- CL-761, CL-772, CL-774: one object for each clear_object_reason_v2 branch in project reason-mix.
-- The caller sets checklist.fixture_owner to the owner issuer in this transaction.
INSERT INTO checklist.projects (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,
    settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
VALUES ('reason-mix',1,'Reason parity','RMIX','owner_only',1,1,1,1,30,1,1,1);
INSERT INTO checklist.project_removal_fences(project_id) VALUES ('reason-mix');
INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
VALUES ('reason-mix',current_setting('checklist.fixture_owner'),1,'[]');
INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
VALUES ('reason-mix','done',1,'Done','done',1),('reason-mix','open',1,'Open','active',2);
INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES ('reason-mix','epic','RMIX-E1',1,'Fixture');
-- CL-774: a purged ticket without a status still counts as closed.
INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,closed_at,details,purged)
SELECT 'reason-mix',t.id,'RMIX-'||t.id,1,'epic',t.status,t.id,'ready',
       clock_timestamp()-make_interval(days=>t.days),t.details::jsonb,t.purged
FROM (VALUES ('due','done',400,'{}',false),('future','done',5,'{}',false),('reopened','open',NULL,'{}',false),
             ('verify','done',400,'{"active_verification_request_id":"vr-1"}',false),('wf','done',400,'{}',false),
             ('human','done',400,'{}',false),('attempt','done',400,'{}',false),('review','done',400,'{}',false),
             ('purged',NULL,400,'{}',true)) t(id,status,days,details,purged);

INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
        bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
SELECT x.id,x.id,'reason-mix',x.ticket,'attachment',1,1,'checklist-managed',
       'projects/reason-mix/tickets/'||x.ticket||'/attachment/'||x.id::text||'/v1/'||x.name,x.name,1,
       sha256(convert_to(x.name,'UTF8')),'available',now(),now()
FROM (VALUES
    ('00000000-0000-4000-8000-000000000001'::uuid,'due','due'),
    ('00000000-0000-4000-8000-000000000002'::uuid,'due','flag'),
    ('00000000-0000-4000-8000-000000000003'::uuid,'due','hold_row'),
    ('00000000-0000-4000-8000-000000000004'::uuid,'due','hold_expired'),
    ('00000000-0000-4000-8000-000000000005'::uuid,'due','reader'),
    ('00000000-0000-4000-8000-000000000006'::uuid,'due','reader_admission'),
    ('00000000-0000-4000-8000-000000000007'::uuid,'due','reference'),
    ('00000000-0000-4000-8000-000000000008'::uuid,'due','series_head'),
    ('00000000-0000-4000-8000-000000000009'::uuid,'due','retained'),
    ('00000000-0000-4000-8000-00000000000a'::uuid,'due','retained_by_key'),
    ('00000000-0000-4000-8000-00000000000b'::uuid,'due','trash_pending'),
    ('00000000-0000-4000-8000-00000000000c'::uuid,'due','trashed'),
    ('00000000-0000-4000-8000-00000000000d'::uuid,'due','attachment_hold'),
    ('00000000-0000-4000-8000-00000000000e'::uuid,'due','hold_source_ref'),
    ('00000000-0000-4000-8000-000000000010'::uuid,'future','future'),
    ('00000000-0000-4000-8000-000000000011'::uuid,'reopened','reopened'),
    ('00000000-0000-4000-8000-000000000012'::uuid,'verify','verify'),
    ('00000000-0000-4000-8000-000000000013'::uuid,'wf','wf'),
    ('00000000-0000-4000-8000-000000000014'::uuid,'human','human'),
    ('00000000-0000-4000-8000-000000000015'::uuid,'attempt','attempt'),
    ('00000000-0000-4000-8000-000000000016'::uuid,'review','review'),
    ('00000000-0000-4000-8000-000000000017'::uuid,'purged','purged'),
    ('00000000-0000-4000-8000-000000000020'::uuid,'due','backed'),
    ('00000000-0000-4000-8000-000000000021'::uuid,'due','sealed'),
    ('00000000-0000-4000-8000-000000000022'::uuid,'due','sealed_removed')) x(id,ticket,name);
-- A reopened ticket keeps the due date that closing set.
UPDATE checklist.objects SET retain_until=clock_timestamp()-interval '300 days'
WHERE id='00000000-0000-4000-8000-000000000011';
UPDATE checklist.objects SET hold=true WHERE id='00000000-0000-4000-8000-000000000002';
UPDATE checklist.objects SET state='trash_pending' WHERE id='00000000-0000-4000-8000-00000000000b';
UPDATE checklist.objects SET state='trashed',trash_key='trash/reason-mix',trashed_at=now(),
       trash_expires_at=now()+interval '31 days'
WHERE id='00000000-0000-4000-8000-00000000000c';

-- Holds, readers and references.
INSERT INTO checklist.storage_holds(id,object_id,revision,kind,state,expires_at) VALUES
    ('rm-hold-row','00000000-0000-4000-8000-000000000003',1,'check','active',NULL),
    ('rm-hold-expired','00000000-0000-4000-8000-000000000004',1,'check','active',now()-interval '1 day'),
    ('rm-hold-reader',NULL,1,'check','released',NULL),
    ('rm-hold-source','00000000-0000-4000-8000-00000000000e',1,'check','released',NULL);
INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability)
VALUES ('reason-mix','rm-att',1,'due','a','managed','available');
INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active) VALUES
    ('00000000-0000-4000-8000-00000000000d','attachment','rm-att','original','reason-mix','due',true),
    ('00000000-0000-4000-8000-000000000007','manifest','rm-manifest','current','reason-mix','due',true),
    ('00000000-0000-4000-8000-000000000008','object_series','00000000-0000-4000-8000-000000000008','current',
     'reason-mix','due',true);
INSERT INTO checklist.storage_holds(id,project_id,attachment_id,revision,kind,state)
VALUES ('rm-hold-att','reason-mix','rm-att',1,'check','active');
INSERT INTO checklist.transfer_grants(id,object_id,method,source_scope,generation,locator,expected_bytes,hold_id,
        created_at,expires_at,issuer_id,issuer_generation)
VALUES ('00000000-0000-4000-9000-000000000001','00000000-0000-4000-8000-000000000005','GET',sha256('s'::bytea),1,
        '{}',1,'rm-hold-reader',now(),now()+interval '4 minutes',current_setting('checklist.fixture_owner'),1),
       ('00000000-0000-4000-9000-000000000002','00000000-0000-4000-8000-000000000006','GET',sha256('s'::bytea),1,
        '{}',1,'rm-hold-reader',now()-interval '1 hour',now()-interval '56 minutes',
        current_setting('checklist.fixture_owner'),1);
INSERT INTO checklist.transfer_admissions(id,grant_id,started_at,deadline)
VALUES (gen_random_uuid(),'00000000-0000-4000-9000-000000000002',now()-interval '1 minute',now()+interval '10 minutes');
SELECT checklist.epic_ref_l3_add_values('record','source:rm-foreign-1','reason-mix',
           ARRAY['00000000-0000-4000-8000-000000000009']),
       checklist.epic_ref_l3_add_values('record','source:rm-foreign-2','reason-mix',
           ARRAY['projects/reason-mix/tickets/due/attachment/00000000-0000-4000-8000-00000000000a/v1/retained_by_key']);

-- Pending ticket work.
INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details)
VALUES ('rm-wf',NULL,NULL,'source_execution',1,NULL,'{"task_id":"wf","state":"running"}');
INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,form_revision,
        blocking,state,created_at,form)
VALUES ('reason-mix','rm-human',1,'human','system','fixture',1,false,'pending',now(),'{}');
-- CL-774: an active attempt that is not the ticket's active_attempt_id, and an open review request.
INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation)
VALUES ('reason-mix','rm-attempt',1,'attempt','rm-session','rm-peer','implementation','active',1);
INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
VALUES ('reason-mix','rm-review-manifest',1,'review',sha256('rm-review'::bytea),1,now());
INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
VALUES ('reason-mix','rm-review',1,'review','rm-review-manifest','review','queued',now());

-- Backup proofs: a full_v1 cleanup generation and an incremental_v2 sealed object.
INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,bucket_role,object_key,
        display_name,size,sha256,state,created_at,updated_at)
VALUES ('00000000-0000-4000-8000-0000000000f1','00000000-0000-4000-8000-0000000000f1','backup_manifest',1,1,
        'checklist-recovery','operator_recovery','system/backups/rm-g1/manifest','m1',1,sha256('m1'::bytea),
        'available',now(),now()),
       ('00000000-0000-4000-8000-0000000000f2','00000000-0000-4000-8000-0000000000f2','backup_manifest',1,1,
        'checklist-recovery','operator_recovery','system/backups/rm-g2/manifest','m2',1,sha256('m2'::bytea),
        'available',now(),now());
INSERT INTO checklist.backup_generations(id,revision,state,created_at,completed_at,manifest_object,manifest_sha256,
        cleanup_proof_order,verified_at,storage_format)
VALUES ('rm-g1',1,'complete',now(),now(),'00000000-0000-4000-8000-0000000000f1',sha256('m1'::bytea),1001,now(),
        'full_v1'),
       ('rm-g2',1,'complete',now(),now(),'00000000-0000-4000-8000-0000000000f2',sha256('m2'::bytea),1002,now(),
        'incremental_v2');
-- CL-772: every object except the backup cases has a full_v1 proof, so that only its own
-- branch keeps it from automatic clearing.
INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
SELECT 'rm-g1',o.id,o.sha256,o.size,'{}',now() FROM checklist.objects o
WHERE o.project_id='reason-mix' AND o.display_name NOT IN ('due','sealed','sealed_removed');
INSERT INTO checklist.backup_sealed_objects(object_id,sha256,size,locator,source_locator,first_backup_id,
        first_proof_order,removed_before_proof_order,sealed_at,verified_at)
SELECT x.id,sha256(convert_to(x.name,'UTF8')),1,
       'system/objects/'||x.id::text||'/'||encode(sha256(convert_to(x.name,'UTF8')),'hex'),
       '{}','rm-g2',x.first_order,x.removed_order,now(),now()
FROM (VALUES ('00000000-0000-4000-8000-000000000021'::uuid,'sealed',1002,NULL::bigint),
             ('00000000-0000-4000-8000-000000000022'::uuid,'sealed_removed',900,1001))
     x(id,name,first_order,removed_order);
