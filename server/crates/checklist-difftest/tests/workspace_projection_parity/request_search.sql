INSERT INTO checklist.human_requests(project_id,id,revision,requester_kind,requester_label,form_revision,
    blocking,state,created_at,form)
SELECT r.project_id,r.id,1,'historical','Fixture',1,false,r.state,statement_timestamp(),
    jsonb_build_object('title',r.title)
FROM (VALUES
    ('project-identity','a-unmatched','pending','Unmatched'),
    ('project-identity','b-title','pending','STRASSE'),
    ('project-identity','c-message','pending','Linked message'),
    ('project-identity','d-response','answered','Saved response'),
    ('project-identity','e-private','pending','Private conversation'),
    ('other-project','a-other','pending','STRASSE')
) r(project_id,id,state,title);

INSERT INTO checklist.conversations(project_id,id,revision,owner_participant,created_at)
VALUES ('project-identity','private-conversation',1,false,statement_timestamp());

INSERT INTO checklist.messages(project_id,id,revision,conversation_id,author,author_kind,origin,kind,
    effective_audience,body,created_at,details)
VALUES ('project-identity','visible-message',1,NULL,'fixture','historical','legacy_other','message',
    'all','Straße',statement_timestamp(),'{"human_request_id":"c-message"}'),
    ('project-identity','private-message',1,'private-conversation','fixture','historical','legacy_other','message',
    'all','Straße',statement_timestamp(),'{"human_request_id":"e-private"}');

INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,created_at,payload)
VALUES ('project-identity','response', 'd-response',1,1,'legacy_human',statement_timestamp(),
    '{"explanation":"Straße"}');
