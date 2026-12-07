INSERT INTO checklist.epics(project_id,id,key,revision,name)
SELECT id,'epic','ID-E1',1,'Fixture' FROM checklist.projects;

INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
SELECT p.id,s.kind,1,s.kind,s.kind,s.position FROM checklist.projects p
CROSS JOIN unnest(ARRAY['queued','review','done','completed']) WITH ORDINALITY s(kind,position);

INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness,updated_at,closed_at)
SELECT p.id,t.id,t.id,1,'epic',t.status,t.id,'work',t.readiness,t.stamp::timestamptz,
    CASE WHEN t.status='done' THEN t.stamp::timestamptz END
FROM (VALUES
    ('project-identity','pickup-new','queued','ready','2026-12-06 05:00:00+00'),
    ('project-identity','pickup-old','queued','ready','2026-12-06 04:00:00+00'),
    ('project-identity','pickup-blocked','queued','ready','2026-12-06 03:00:00+00'),
    ('project-identity','draft-ticket','queued','draft','2026-12-06 02:00:00+00'),
    ('project-identity','review-ticket','review','ready','2026-12-06 02:00:00+00'),
    ('project-identity','done-ticket','done','ready','2026-12-06 01:00:00+00'),
    ('project-identity','imported-done','completed','ready','2026-12-05 00:00:00+00'),
    ('project-identity','old-done','done','ready','2026-11-30 00:00:00+00'),
    ('other-project','foreign-pickup','queued','ready','2026-12-06 01:00:00+00')
) t(project_id,id,status,readiness,stamp) JOIN checklist.projects p ON p.id=t.project_id;

UPDATE checklist.tickets SET details='{"completed_at":"2026-12-05T00:00:00Z"}'
WHERE project_id='project-identity' AND id='imported-done';

INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
VALUES ('project-identity','required',1,'pickup-blocked','draft-ticket','depends_on',true,'active'),
       ('project-identity','ordered',1,'pickup-old','draft-ticket','depends_on',false,'active');

INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
VALUES ('project-identity','manifest',1,'review-ticket',decode(repeat('00',32),'hex'),1,'2026-12-06 00:00:00+00');

UPDATE checklist.tickets SET current_manifest_id='manifest'
WHERE project_id='project-identity' AND id='review-ticket';

INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
VALUES ('project-identity','request-review',1,'review-ticket','manifest','functional','queued','2026-12-06 01:00:00+00');

INSERT INTO checklist.reviews(project_id,id,revision,task_id,review_request_id,manifest_id,actor,gate,verdict,created_at)
SELECT 'project-identity','review-'||n,1,'review-ticket','request-review','manifest','reviewer','functional','pass',
    timestamptz '2026-12-06 00:00:00+00'+n*interval '1 minute'
FROM generate_series(1,4) n;
