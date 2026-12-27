INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order) VALUES
  ('project-identity','st-act',1,'In progress','active',2),
  ('project-identity','st-rev',1,'Review','review',3),
  ('project-identity','st-blk',1,'Blocked','blocked',4),
  ('project-identity','st-prk',1,'Parked','parked',5),
  ('project-identity','st-don',1,'Done','done',6),
  ('project-identity','st-can',1,'Canceled','canceled',7)
ON CONFLICT DO NOTHING;
INSERT INTO checklist.triages(project_id,id,key,revision,name,archived,created_at,details) VALUES
  ('project-identity','tr-60','ID-T60',1,'Large Plan',false,now(),'{"purpose":"Sixty members"}'),
  ('project-identity','tr-empty','ID-T61',1,'Empty Plan',false,now(),'{"purpose":"None"}'),
  ('project-identity','tr-arch','ID-T62',1,'Old Plan',true,now(),'{"purpose":"Past"}');
INSERT INTO checklist.triage_orchestrations(project_id,id,revision,triage_id,session_id,
  authorization_generation,state,started_at,details)
VALUES ('project-identity','orch-60',1,'tr-60','agent',1,'active',now(),
  '{"actor_display":"Conductor","progress":"Step 2 of 4"}');
INSERT INTO checklist.epics(project_id,id,key,revision,name,archived,details) VALUES
  ('project-identity','ep-prog','ID-E2',1,'Progress Epic',false,'{"brief":"Full epic brief","summary":"Short"}'),
  ('project-identity','ep-arch','ID-E3',1,'Archived Epic',true,'{"brief":"Old brief"}');
