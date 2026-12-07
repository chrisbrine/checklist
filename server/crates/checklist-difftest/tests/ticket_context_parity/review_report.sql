UPDATE checklist.reviews SET details=details||'{"actor_session_id":"report-reviewer"}'
WHERE project_id='project-identity' AND id='verdict';
UPDATE checklist.attempts SET session_id='report-reviewer',details=details||'{"installation":"report-installation"}'
WHERE project_id='project-identity' AND id='attempt-1';

INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size,created_at,details)
VALUES ('project-identity','review-report',3,'context-ticket','Replacement report','managed','available',
    sha256('replacement'),22,'2026-12-05 00:03:30+00',
    '{"review_attempt_id":"attempt-1","review_request_id":"review-request","target_manifest_id":"target",
      "evidence_class":"reviewer_report","author":"fixture-reviewer","author_session_id":"report-reviewer",
      "author_installation":"report-installation",
      "review_object_id":"f7bb7e22-ce3c-4d2e-91d3-0208ae60b4cf"}');

INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
    object_key,display_name,size,sha256,state,created_at,updated_at)
VALUES ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b4cf','a9674ad9-eb5a-47a0-80e1-ce43a8412605',
    'project-identity','context-ticket','attachment',1,1,'managed','earlier-report',
    'Exact retained report',10,sha256('report'),'available','2026-12-05 00:03:30+00','2026-12-05 00:03:30+00'),
    ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b4ce','a9674ad9-eb5a-47a0-80e1-ce43a8412605',
    'project-identity','context-ticket','attachment',2,2,'managed','replacement-report',
    'Replacement report',22,sha256('replacement'),'available','2026-12-05 00:04:30+00','2026-12-05 00:04:30+00');

INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
VALUES ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b4cf','attachment','review-report','original','project-identity','context-ticket',false),
    ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b4ce','attachment','review-report','original','project-identity','context-ticket',true);

INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
    object_key,display_name,size,sha256,state,created_at,updated_at,provider_version)
SELECT sample.id::uuid,sample.id::uuid,'project-identity','context-ticket','attachment',1,1,'managed',sample.name,
    sample.name,10,sha256('report'),'available','2026-12-05 00:03:30+00','2026-12-05 00:03:30+00',sample.provider
FROM (VALUES
    ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b4c1','mismatched-installation',NULL),
    ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b4c2','unsupported-provider-version','fixture-version'),
    ('f7bb7e22-ce3c-4d2e-91d3-0208ae60b4c3','unavailable-active-reference',NULL)
) sample(id,name,provider);

INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size,created_at,details)
SELECT o.project_id,o.display_name,1,o.ticket_id,o.display_name,'managed',
    CASE WHEN o.display_name='unavailable-active-reference' THEN 'missing' ELSE 'available' END,
    o.sha256,o.size,o.created_at,a.details||jsonb_build_object('review_object_id',o.id,'author_installation',
        CASE WHEN o.display_name='mismatched-installation' THEN 'other-installation' ELSE 'report-installation' END)
FROM checklist.objects o JOIN checklist.attachments a ON a.project_id=o.project_id AND a.id='review-report'
WHERE o.display_name IN ('mismatched-installation','unsupported-provider-version','unavailable-active-reference');

INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
SELECT o.id,'attachment',o.display_name,'original',o.project_id,o.ticket_id,true FROM checklist.objects o
WHERE o.display_name IN ('mismatched-installation','unsupported-provider-version','unavailable-active-reference');
