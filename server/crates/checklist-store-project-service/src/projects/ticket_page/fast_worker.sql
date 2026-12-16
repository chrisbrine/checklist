SELECT
    (SELECT COALESCE(sum(ticket_count), 0)::bigint
     FROM checklist.ticket_category_counters
     WHERE project_id = ANY($1::text[]) AND bucket = ANY($4::text[])) AS total,
    COALESCE((SELECT jsonb_agg(jsonb_build_object(
        'project_id', r.project_id, 'id', r.id, 'storage_order', r.storage_order
    ) ORDER BY r.ord) FROM (
        SELECT t.project_id::text, t.id::text, t.storage_order, row_number() OVER () AS ord
        FROM (
            SELECT t.project_id, t.id, t.storage_order
            FROM checklist.tickets t
            WHERE t.project_id = ANY($1::text[]) AND t.archived = $2
              AND NOT t.purged AND NOT t.trashed
              /*BOUND*/
            ORDER BY t.storage_order /*DIR*/, t.id COLLATE "C" /*DIR*/, t.project_id COLLATE "C" /*DIR*/
            LIMIT $3
        ) t
    ) r), '[]'::jsonb) AS rows
