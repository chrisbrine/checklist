WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.messages (project_id,id,revision,task_id,triage_id,epic_id,reply_to,conversation_id,
    author,author_kind,origin,kind,audience,effective_audience,body,storage_order,
    requires_action,pickup_pending,created_at,details)
SELECT project,id,revision,d->>'task_id',d->>'triage_id',d->>'epic_id',d->>'reply_to',d->>'conversation_id',
    d->>'author',
    CASE WHEN d->>'author' IN ('human_ui','owner') THEN 'owner'
         WHEN d->>'author' IN ('system','service') THEN 'system' ELSE 'historical' END,
    CASE WHEN d->>'origin' IN ('human_ui','owner_verified') THEN 'legacy_human'
         ELSE coalesce(d->>'origin','legacy_other') END,
    CASE WHEN NOT d ? 'kind' THEN 'note' WHEN jsonb_typeof(d->'kind')='string' THEN d->>'kind' END,
    d->>'audience',coalesce(d->>'audience','all'),d->>'body',ord,
    coalesce(d->'requires_action','false'::jsonb)::boolean,coalesce(d->'pickup_pending','false'::jsonb)::boolean,
    (d->>'created_at')::timestamptz,d
FROM input
