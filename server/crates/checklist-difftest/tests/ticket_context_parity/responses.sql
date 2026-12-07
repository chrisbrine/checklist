UPDATE checklist.human_requests SET task_id='context-ticket',details='{"continuation_message_id":"foreign-note"}'
WHERE project_id='project-identity' AND id='request';

INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,created_at,payload)
VALUES ('project-identity','exact-response','request',1,1,'legacy_human','2026-12-06 01:00:00+00',
        '{"continuation_message_id":"foreign-note"}'),
       ('project-identity','ambiguous-response','request',1,1,'legacy_human','2026-12-06 02:00:00+00',
        '{"continuation_message_id":"one-of-two"}');

INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,
    body,created_at,details)
SELECT project,id,1,'context-ticket','owner','owner','legacy_human','note','all','Fixture note',
    '2026-12-06 02:30:00+00',jsonb_build_object('human_request_id','request','human_response_id',response,
       'form_revision',form_revision)
FROM (VALUES ('project-identity','legacy-note','exact-response',1),
             ('project-identity','stale-form-note','exact-response',2),
             ('project-identity','unknown-form-note','exact-response',NULL),
             ('project-identity','one-of-two','ambiguous-response',1),
             ('project-identity','other-of-two','ambiguous-response',1),
             ('other-project','foreign-note','exact-response',1)) m(project,id,response,form_revision);
