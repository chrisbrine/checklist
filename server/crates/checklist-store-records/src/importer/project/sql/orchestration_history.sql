WITH snapshots AS (
    SELECT t.project_id,t.id AS triage_id,e.seq,0 AS priority,e.payload->'orchestration' AS d
    FROM checklist.events e
    JOIN checklist.triages t ON (t.project_id,t.id)=(e.project_id,e.entity_id)
    WHERE e.kind IN ('triage_orchestration_start','triage_orchestration_checkpoint',
        'triage_orchestration_finish','triage_orchestration_takeover','triage_orchestration_resume',
        'triage_orchestration_rebound','triage_orchestration_taken_over')
    UNION ALL
    SELECT t.project_id,t.id,NULL,1,h.d FROM checklist.triages t
    CROSS JOIN LATERAL jsonb_array_elements(
        CASE WHEN jsonb_typeof(t.details->'orchestration_history')='array'
             THEN t.details->'orchestration_history' ELSE '[]'::jsonb END) h(d)
    UNION ALL
    SELECT project_id,id,NULL,2,details->'orchestration' FROM checklist.triages
), latest AS (
    SELECT DISTINCT ON (project_id,triage_id,d->>'id') project_id,triage_id,d,
           (d->>'revision')::bigint AS revision
    FROM snapshots WHERE jsonb_typeof(d)='object'
    ORDER BY project_id,triage_id,d->>'id',(d->>'revision')::bigint DESC NULLS LAST,
             priority DESC,seq DESC NULLS LAST
)
INSERT INTO checklist.triage_orchestrations (project_id,id,revision,triage_id,
    session_id,authorization_generation,state,started_at,ended_at,prior_id,details)
SELECT project_id,d->>'id',coalesce(revision,1),triage_id,d->>'session_id',
    coalesce(g.mapped,1),
    CASE WHEN d->>'finished_at' IS NULL THEN 'fenced' ELSE d->>'state' END,
    (d->>'started_at')::timestamptz,coalesce((d->>'finished_at')::timestamptz,$1),
    d->>'previous_orchestration_id',d
FROM latest
LEFT JOIN pg_temp.move_generations g ON
    (g.session,g.source)=(d->>'session_id',d->>'session_authorization_generation')
