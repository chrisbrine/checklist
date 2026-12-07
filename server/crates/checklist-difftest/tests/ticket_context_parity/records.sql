INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state,started_at,details)
SELECT 'project-identity','attempt-'||n,1,'context-ticket','implementation','finished',
    timestamptz '2026-12-06 00:00:00+00'+n*interval '1 minute',
    '{"internal-field":"private fixture"}'
FROM generate_series(0,50) n;

INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state,started_at)
VALUES ('other-project','foreign-attempt',1,'context-ticket','implementation','finished','2026-12-06 01:00:00+00');

INSERT INTO checklist.workflow_records(project_id,id,task_id,family,revision,parent_id,actor,created_at,details)
VALUES ('project-identity','checkpoint','context-ticket','checkpoint',1,'attempt-50','fixture-owner',
    '2026-12-06 01:00:00+00','{"progress":"Synthetic checkpoint"}');

INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
    form_revision,blocking,state,created_at,form)
VALUES ('project-identity','answered-context',2,'context-ticket','historical','Fixture',1,false,'answered',
    '2026-12-05 00:00:00+00','{"title":"Fixture question"}');

INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,created_at,payload)
VALUES ('project-identity','response','answered-context',1,1,'legacy_human','2026-12-05 00:01:00+00','{}');

INSERT INTO checklist.manifests(project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,created_at,details)
VALUES ('project-identity','target',1,'context-ticket','attempt-0',decode(repeat('00',32),'hex'),1,
    '2026-12-05 00:02:00+00','{"required_gates":["review"]}');

INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
VALUES ('project-identity','review-request',1,'context-ticket','target','review','closed','2026-12-05 00:03:00+00');

UPDATE checklist.attempts
SET phase='review',principal='fixture-reviewer',review_request_id='review-request',manifest_id='target',gate='review',
    details='{"final_report":"Fixture report"}'
WHERE project_id='project-identity' AND id='attempt-1';

INSERT INTO checklist.reviews(project_id,id,revision,task_id,review_request_id,manifest_id,actor,gate,verdict,created_at,details)
VALUES ('project-identity','verdict',1,'context-ticket','review-request','target','fixture-reviewer','review','fail',
    '2026-12-05 00:04:00+00','{"review_attempt_id":"attempt-1","reason":"Fixture rationale"}');

INSERT INTO checklist.findings(project_id,id,revision,task_id,gate,severity,state,first_review_id,
    latest_resolution_id,created_at,details)
VALUES ('project-identity','finding',2,'context-ticket','review','blocking','waived','verdict',
    'resolution','2026-12-05 00:05:00+00','{"manifest_id":"target"}');

INSERT INTO checklist.workflow_records(project_id,id,task_id,family,revision,parent_id,state,actor,created_at,details)
VALUES ('project-identity','resolution','context-ticket','finding_resolution',1,'finding','waived','fixture-owner',
    '2026-12-05 00:06:00+00','{"reason":"Fixture waiver"}');

INSERT INTO checklist.workflow_records(project_id,id,task_id,family,revision,parent_id,state,details)
VALUES ('project-identity','undated-source','context-ticket','source_execution',1,'attempt-0','ended','{}');
