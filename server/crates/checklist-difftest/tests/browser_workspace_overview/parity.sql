INSERT INTO checklist.tickets
    (project_id,id,key,revision,epic_id,status_id,title,brief,kind,readiness,sort_order,created_at,updated_at)
SELECT 'proj-alpha','a-'||n,'AL-'||n,1,'epic','queued',
    CASE WHEN n=3 THEN 'Investigate NeedleMatch regression' ELSE 'Alpha open ticket '||n END,
    CASE WHEN n=2 THEN 'HiddenBriefNeedle' ELSE '' END,'work','ready',1,now(),now()
FROM generate_series(1,7) n;

INSERT INTO checklist.tickets
    (project_id,id,key,revision,epic_id,status_id,title,kind,readiness,archived,trashed)
SELECT p,id,key,1,'epic',status,title,'work','ready',archived,trashed FROM (VALUES
    ('proj-alpha','a-done','AL-8','done','Done item',false,false),
    ('proj-alpha','a-arch','AL-9','queued','Archived item',true,false),
    ('proj-alpha','a-trash','AL-10','queued','Trashed item',false,true),
    ('proj-beta','b-done','BE-1','done','Beta done',false,false),
    ('proj-hidden','h-1','HI-1','queued','NeedleMatch hidden',false,false),
    ('proj-archived','ar-1','AR-1','queued','NeedleMatch archived',false,false)
) AS t(p,id,key,status,title,archived,trashed);

INSERT INTO checklist.human_requests
    (project_id,id,revision,task_id,requester_kind,requester_label,form_revision,blocking,state,
     owner_snoozed,created_at,form,details)
SELECT p,id,1,task,'system','System',1,false,state,snoozed,now(),
    jsonb_build_object('title',title),jsonb_build_object('kind',kind)
FROM (VALUES
    ('proj-alpha','req-1','a-1','Choose option one','pending',false,'question'),
    ('proj-alpha','req-2','a-2','Check result two','pending',false,'question'),
    ('proj-alpha','req-3','a-3','Review NeedleMatch plan','open',false,'question'),
    ('proj-alpha','req-4','a-4','Snoozed follow-up','pending',true,'question'),
    ('proj-alpha','req-done','a-5','Already answered','answered',false,'question'),
    ('proj-alpha','req-cancel','a-6','Canceled ask','canceled',false,'question'),
    ('proj-alpha','req-backup',NULL,'Owner backup retention','pending',false,'backup'),
    ('proj-hidden','req-hidden','h-1','Hidden ask','pending',false,'question'),
    ('proj-archived','req-arch','ar-1','Archived ask','pending',false,'question')
) AS r(p,id,task,title,state,snoozed,kind);
