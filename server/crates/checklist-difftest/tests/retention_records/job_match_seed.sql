-- CL-696 differential fixture: retained headers and items with nested keys and
-- strings, numbers, booleans, nulls, 600-character tokens, Unicode and an empty
-- string, beside a header and items of the two kinds the match leaves out.
-- `project-identity` and `other-project` are the identity fixture's projects.
INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details,last_error_code,created_at)
VALUES ('job-import','project-identity',1,'attachment_import','completed',
        jsonb_build_object('attachment_id','att-1','long',repeat('x',600),'unicode','ключ-🙂',
            'nested','{"deep":["tok-a",{"tok-key":1}],"n":5,"b":true,"z":null}'::jsonb),
        NULL,'2026-12-16 02:17:33.034663+00'),
       ('job-archive','other-project',1,'archive_cleanup','completed','{"k":"tok-shared"}',
        'ERR_X','2026-12-16 02:17:33.034663+00'),
       ('job-delete','project-identity',1,'ticket_object_delete','completed',
        '{"k":"tok-excluded","attachment_id":"att-1"}',NULL,NULL),
       ('job-pass','project-identity',1,'ticket_cleanup_pass','completed','{"tok-excluded-key":"v"}',NULL,NULL);
INSERT INTO checklist.storage_job_items(job_id,section,ordinal,state,descriptor)
VALUES ('job-import','objects',0,'removed','{"id":"item-1","ref":"tok-shared","arr":["a1",["a2"]],"obj":{"inner-key":"inner"}}'),
       ('job-import','objects',1,'removed','{"weird":"","num":"5","flag":false}'),
       ('job-import','objects',2,'removed',jsonb_build_object('long',repeat('y',600))),
       ('job-archive','objects',3,'removed','{"attachment_id":"att-1"}'),
       ('job-archive','objects',4,'removed','{"k":"tok-b","list":[1,2,"tok-a"]}'),
       ('job-delete','objects',5,'removed','{"k":"tok-excluded-item"}');
