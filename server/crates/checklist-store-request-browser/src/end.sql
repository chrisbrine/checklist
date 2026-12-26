    ) END) COLLATE "pg_unicode_fast"),casefold($2 COLLATE "pg_unicode_fast"))>0
), selected AS (
    SELECT * FROM filtered WHERE $3='all' OR row->>'status'=$3
    ORDER BY created_at DESC,project_id,id LIMIT $4 OFFSET $5
)
SELECT count(*) FILTER (WHERE row->>'status'='open')::text,
       count(*) FILTER (WHERE row->>'status'='snoozed')::text,
       count(*) FILTER (WHERE row->>'status'='answered')::text,
       COALESCE((SELECT jsonb_agg(row ORDER BY created_at DESC,project_id,id) FROM selected),'[]'::jsonb)
FROM filtered
