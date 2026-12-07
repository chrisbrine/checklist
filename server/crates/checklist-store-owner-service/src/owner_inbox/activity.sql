WITH matching AS NOT MATERIALIZED (
    SELECT e.id,e.project_id,e.kind,e.occurred_at,e.seq,
        CASE WHEN jsonb_typeof(e.payload->'reason')='string' THEN e.payload->>'reason' END AS reason
    FROM checklist.events e WHERE e.project_id::text=ANY($1::text[])
        AND e.seq<=$2 AND e.visibility IN ('project','owner','session','conversation')
), filtered AS NOT MATERIALIZED (
    SELECT * FROM matching WHERE $3='' OR strpos(lower(kind),lower($3))>0
        OR strpos(lower(replace(kind,'_',' ')),lower($3))>0
        OR strpos(lower(reason),lower($3))>0
), page AS (
    SELECT * FROM filtered ORDER BY occurred_at DESC,seq DESC OFFSET $4 LIMIT $5
)
SELECT (SELECT count(*) FROM filtered) AS total,
    COALESCE(jsonb_agg(jsonb_build_object(
        'id',id,'project_id',project_id,'kind',left(kind,128),'occurred_at',occurred_at,
        'data',jsonb_strip_nulls(jsonb_build_object('reason',left(reason,256)))
    ) ORDER BY occurred_at DESC,seq DESC),'[]'::jsonb) AS rows
FROM page
