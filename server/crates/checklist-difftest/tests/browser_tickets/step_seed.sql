INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order) VALUES
  ('project-identity','st-act',1,'In progress','active',2),
  ('project-identity','st-rev',1,'Review','review',3),
  ('project-identity','st-don',1,'Done','done',4),
  ('project-identity','st-can',1,'Canceled','canceled',5),
  ('project-identity','st-cls',1,'Closed Custom','closed',6)
ON CONFLICT DO NOTHING;
INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,readiness,
    archived,trashed,assigned_owner,closed_at,details) VALUES
  ('project-identity','s-draft','ID-101',1,'epic','ready','Draft brief','Concrete plan','draft',false,false,false,NULL,'{}'),
  ('project-identity','s-nobrief','ID-102',1,'epic','ready','Draft empty','','draft',false,false,false,NULL,'{}'),
  ('project-identity','s-arch-done','ID-103',1,'epic','st-don','Arch Done','B','ready',true,false,false,now(),'{"archived_at":"2026-12-03T12:00:00Z"}'),
  ('project-identity','s-arch-other','ID-104',1,'epic','st-cls','Arch Other','B','ready',true,false,false,now(),'{"archived_at":"2026-12-03T12:00:00Z"}'),
  ('project-identity','s-closed-other','ID-105',1,'epic','st-cls','Closed Other','B','ready',false,false,false,now(),'{}'),
  ('project-identity','s-dup','ID-106',1,'epic','st-can','Dup','B','ready',false,false,false,now(),'{"disposition":"superseded","duplicate_of_task_id":"ticket-one"}'),
  ('project-identity','s-canceled-prereq','ID-107',1,'epic','st-can','Canceled P','B','ready',false,false,false,now(),'{}'),
  ('project-identity','s-waits','ID-108',1,'epic','ready','Waits','B','ready',false,false,false,NULL,'{}'),
  ('project-identity','s-owner-claim','ID-109',1,'epic','st-act','Owner work','B','ready',false,false,true,NULL,'{}'),
  ('project-identity','s-other-ready','ID-110',1,'epic','ready','Other ready','B','ready',false,false,false,NULL,'{}'),
  ('project-identity','s-owner-start','ID-111',1,'epic','ready','Yours','B','ready',false,false,true,NULL,'{}'),
  ('project-identity','s-hold','ID-112',1,'epic','st-rev','Held','B','ready',false,false,false,NULL,'{"release_hold":{"release_set":"R12"}}'),
  ('project-identity','s-unnamed','ID-113',1,'epic','st-act','Unnamed holder','B','ready',false,false,false,NULL,'{"work_health":{"withheld":true}}'),
  ('project-identity','s-old-gate','ID-114',1,'epic','st-rev','Old manifest gate','B','ready',false,false,false,NULL,'{"acceptance_revision":2}'),
  ('project-identity','s-complete','ID-115',1,'epic','st-rev','Completable','B','ready',false,false,false,NULL,'{"acceptance_revision":1,"pending_policy_revision":3}');
INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
  VALUES ('project-identity','dep-can',1,'s-waits','s-canceled-prereq','depends_on',true,'active');
INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state,details)
  VALUES ('unnamed-agent',1,'codex',1,'active','{}');
INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,started_at,details) VALUES
  ('project-identity','att-owner',1,'s-owner-claim',NULL,'fixture-owner','implementation','active',now(),'{"origin":"owner_verified"}'),
  ('project-identity','att-unnamed',1,'s-unnamed','unnamed-agent','unnamed','implementation','active',now(),'{}');
UPDATE checklist.tickets SET active_attempt_id='att-owner' WHERE project_id='project-identity' AND id='s-owner-claim';
UPDATE checklist.tickets SET active_attempt_id='att-unnamed' WHERE project_id='project-identity' AND id='s-unnamed';
INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at) VALUES
  ('project-identity','m-old',1,'s-old-gate',decode(repeat('3a',32),'hex'),1,now()),
  ('project-identity','m-cur',1,'s-old-gate',decode(repeat('3b',32),'hex'),2,now()),
  ('project-identity','m-ok',1,'s-complete',decode(repeat('3c',32),'hex'),1,now());
UPDATE checklist.tickets SET current_manifest_id='m-cur' WHERE project_id='project-identity' AND id='s-old-gate';
UPDATE checklist.tickets SET current_manifest_id='m-ok' WHERE project_id='project-identity' AND id='s-complete';
INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at) VALUES
  ('project-identity','rr-old',1,'s-old-gate','m-old','review','pass',now()),
  ('project-identity','rr-ok',1,'s-complete','m-ok','review','pass',now());
INSERT INTO checklist.reviews(project_id,id,revision,task_id,review_request_id,manifest_id,actor,gate,verdict,created_at) VALUES
  ('project-identity','rv-old',1,'s-old-gate','rr-old','m-old','reviewer','review','pass',now()),
  ('project-identity','rv-ok',1,'s-complete','rr-ok','m-ok','reviewer','review','pass',now());
INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,created_at,details)
  VALUES ('alias-1','project-identity','s-complete','task_alias',1,now(),'{"alias":"OLD-115"}');
