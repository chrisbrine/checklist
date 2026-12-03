, eligible AS MATERIALIZED (
    SELECT * FROM requests
    UNION ALL SELECT kind,project,id,row,revisions FROM drafts WHERE NOT check_draft
    UNION ALL SELECT * FROM published
), page AS (
    SELECT kind,project COLLATE "C" AS project,id COLLATE "C" AS id,row
    FROM eligible
    WHERE row->>'status'=$6 AND (kind,project COLLATE "C",id COLLATE "C")>($3,$4,$5)
    ORDER BY kind,project,id LIMIT $7
)
SELECT count(*) FILTER (WHERE row->>'status'='open') AS actionable,
       count(*) FILTER (WHERE row->>'status'=$6) AS total,
       checklist.owner_inbox_digest(
           sha256(convert_to(jsonb_build_array(kind,project,id,row,revisions)::text,'UTF8'))
           ORDER BY kind,project COLLATE "C",id COLLATE "C") AS digest,
       NOT EXISTS (SELECT FROM detached m
           WHERE m.body->>'id' IS DISTINCT FROM m.id::text
              OR m.body->>'project_id' IS DISTINCT FROM m.project_id::text
              OR m.body->>'round_id' IS DISTINCT FROM m.round_id::text
              OR jsonb_typeof(m.body->'items') IS DISTINCT FROM 'array') AS manifests_valid,
       COALESCE((SELECT jsonb_agg(jsonb_build_array(kind,project,id,row) ORDER BY kind,project,id)
                 FROM page),'[]'::jsonb) AS rows
FROM eligible
