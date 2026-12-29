-- One ticket with everything that its answers can name, for the examples of the shared pages (CL-993).
INSERT INTO checklist.integration_connections
    (id,provider_id,host,account_display,setup_method,credential_kind,state,revoked_at,created_at,created_by,updated_at)
VALUES ('account','github','github.com','Example','token','token','revoked',now(),now(),'fixture',now());
INSERT INTO checklist.integration_links
    (id,connection_id,provider_id,host,external_scope,scope_display,visibility,project_id,epic_mode,start_mode,
     write_back_config,state,health_state,created_at,created_by,updated_at)
VALUES ('app','account','github','github.com','example/app','example/app','private','project-identity','create_on_first_item',
     'only_new','{}','no_account','healthy',now(),'fixture',now());
INSERT INTO checklist.external_items
    (id,provider_id,host,external_scope,external_id,external_key,short_ref,url,project_id,link_id,task_id,relation_kind,
     disposition,normalized_state,state_label,visibility,counts,first_retrieved_at,observed_at,content_sha256,
     latest_activity_summary,created_at,updated_at)
VALUES ('issue','github','github.com','example/app','7','example/app#7','#7','https://github.com/example/app/issues/7',
     'project-identity','app','ticket-one','linked','linked','open','Open','private',
     '{"events":3,"users":2,"comments":4,"reactions":1,"last_seen_at":"2026-12-28T10:00:00Z"}',
     now(),now(),decode(repeat('ab',32),'hex'),'One new comment',now(),now());
INSERT INTO checklist.integration_actions
    (id,project_id,task_id,external_item_id,link_id,connection_id,trigger_event,action_kind,idempotency_marker,comment_body,
     state,due_at,last_error_code,created_at,updated_at,completed_at)
VALUES ('comment','project-identity','ticket-one','issue','app','account','cancel','comment','marker','Canceled here.',
     'failed',now(),'rate_limited',now(),now(),now());
-- The attempt works now and has told about it.
UPDATE checklist.attempts SET state='active',details=details||'{"last_checkpoint":"2026-12-28T10:00:00Z"}' WHERE id='attempt';
UPDATE checklist.tickets SET active_attempt_id='attempt' WHERE id='ticket-one';
-- A verdict with its reasons, and a finding that the owner waived.
UPDATE checklist.reviews SET details='{"reason":"One case is missing","report":"Two of three cases ran"}' WHERE id='verdict';
UPDATE checklist.findings SET state='waived',details=details||'{"waived_reason":"Known and accepted"}' WHERE id='finding';
INSERT INTO checklist.findings (project_id,id,revision,task_id,gate,severity,state,first_review_id,created_at,details)
VALUES ('project-identity','repaired',1,'ticket-one','review','low','resolved','verdict',now(),
     '{"text":"A name was wrong","resolution":"Renamed"}');
-- A picture with a preview, and a file whose original was cleaned up.
INSERT INTO checklist.objects
    (id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
VALUES ('5373bda3-9137-4200-a2f6-bbfaaae44f41','5373bda3-9137-4200-a2f6-bbfaaae44f41','project-identity','ticket-one','attachment',1,3,
     'checklist-managed','preview-object','Preview',10,decode(repeat('cd',32),'hex'),'available',now(),now());
INSERT INTO checklist.object_references (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
VALUES ('5373bda3-9137-4200-a2f6-bbfaaae44f41','attachment','image','preview','project-identity','ticket-one',true);
INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size,details)
VALUES ('project-identity','cleaned',1,'ticket-one','Old picture','managed','original_cleaned',decode(repeat('ef',32),'hex'),10,
     '{"content_type":"image/png","cleaned_at":"2026-12-28T10:00:00Z"}');
INSERT INTO checklist.objects
    (id,object_series_id,project_id,kind,revision,object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
VALUES ('5373bda3-9137-4200-a2f6-bbfaaae44f42','5373bda3-9137-4200-a2f6-bbfaaae44f42','project-identity','project_icon',1,1,
     'checklist-managed','icon-object','icon.png',10,decode(repeat('aa',32),'hex'),'available',now(),now());
INSERT INTO checklist.object_references (object_id,ref_kind,ref_id,representation,project_id,active)
VALUES ('5373bda3-9137-4200-a2f6-bbfaaae44f42','project','project-identity','icon','project-identity',true);
