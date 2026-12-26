INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,recipient_generation,
    state,created_at,external_outcome)
 SELECT 'project-identity','d'||i,1,'notice1','painter',1,'queued',now(),'never_dispatched' FROM generate_series(2,5000) i;
INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
 SELECT 'project-identity','manifest'||i,1,'ticket-cache-1',decode(repeat('cd',32),'hex'),1,now()+i*interval '1 second',
 jsonb_build_object('evidence',jsonb_build_object('artifact_refs',(SELECT jsonb_agg(jsonb_build_object(
 'attachment_id','drawing'||n,'name','drawing'||n,'sha256',repeat('ab',32)) ORDER BY n) FROM generate_series(1,300) n)))
 FROM generate_series(1,2) i;
UPDATE checklist.human_requests SET target_manifest_id='manifest2',target_digest=decode(repeat('cd',32),'hex'),
 details=details || jsonb_build_object('form_history',(SELECT jsonb_agg(jsonb_build_object(
 'form_revision',i,'form_identity',repeat('1',64),'target_attachment_id','image'||i,
 'target_sha256',repeat('ab',32),'questions',jsonb_build_array(jsonb_build_object('type','choice','id','q',
 'prompt','Earlier','options',jsonb_build_array(jsonb_build_object('id','red','label','Burnt sienna'))))) ORDER BY i)
 FROM generate_series(1,300) i)) WHERE id='r';
UPDATE checklist.request_responses SET form_revision=1,payload=jsonb_build_object('action','answered','complete',false,
 'form_identity',repeat('1',64),'answers','[{"question_id":"q","option_ids":["red"]}]'::jsonb) WHERE id='a61';
UPDATE checklist.request_responses SET form_revision=1 WHERE id='a62';
