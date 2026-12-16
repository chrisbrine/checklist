-- CL-682 tests: $2 project events dated ten days back, before the closed policy,
-- that name nothing a purge looks for, each with a few typical string fields.
WITH clock AS (
    UPDATE checklist.installation SET event_head=event_head+$2
    RETURNING event_head-$2 AS base,statement_timestamp()-interval '240 hours' AS at
), keys AS (
    INSERT INTO checklist.event_ids(id,seq,occurred_at)
    SELECT gen_random_uuid()::text,base+n,at FROM clock,generate_series(1,$2) n RETURNING *
)
INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,entity_kind,
    visibility,payload)
SELECT id,seq,occurred_at,$1,'other-'||(seq%5000),'fixture','task_edited','task','project',
       jsonb_build_object('task_id','other-'||(seq%5000),'field','brief','revision',seq,
           'before',md5(seq::text),'after',md5((seq+1)::text),'session',md5((seq%300)::text))
FROM keys
