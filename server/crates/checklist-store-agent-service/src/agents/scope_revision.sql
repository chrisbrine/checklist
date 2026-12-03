SELECT sha256(convert_to(COALESCE(jsonb_agg(jsonb_build_array(p.id,r.revision)
                    ORDER BY p.id COLLATE "C")::text,'[]'),'UTF8'))
FROM unnest($1::text[]) AS p(id)
LEFT JOIN checklist.agents_scope_revision r
    ON r.project_id=p.id COLLATE "C" AND r.family=$2 AND r.selector=$3
