INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
 VALUES ('project-identity','manifest',1,'ticket-cache-1',decode(repeat('2b',32),'hex'),1,now());
UPDATE checklist.tickets SET current_manifest_id='manifest' WHERE id='ticket-cache-1';
INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at,details)
 VALUES ('project-identity','review_request',1,'ticket-cache-1','manifest','human_approval','queued',now(),'{}');
INSERT INTO checklist.reviews(project_id,id,revision,task_id,review_request_id,manifest_id,actor,gate,verdict,created_at)
 VALUES ('project-identity','review',1,'ticket-cache-1','review_request','manifest','fixture','human_approval','reject',now());
INSERT INTO checklist.findings(project_id,id,revision,task_id,gate,severity,state,first_review_id,created_at)
 VALUES ('project-identity','finding',1,'ticket-cache-1','human_approval','high','open','review',now());
UPDATE checklist.human_requests SET form='{"title":"Inspect the image","questions":[{"id":"approve","type":"approval","prompt":"Approve?"}],
 "review_request_id":"review_request","target_attachment_id":"image","target_manifest_id":"manifest"}',
 target_attachment_id='image',target_manifest_id='manifest',target_digest=decode(repeat('ab',32),'hex') WHERE id='r';
