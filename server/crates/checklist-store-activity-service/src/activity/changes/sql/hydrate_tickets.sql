SELECT t.project_id, t.id, t.subject
FROM unnest($1::text[], $2::text[]) AS k(project_id, id)
CROSS JOIN LATERAL (
    SELECT t.project_id::text AS project_id, t.id::text AS id,
           jsonb_build_object('kind','task','id',t.id,'key',t.key,'title',t.title,'project_id',t.project_id) AS subject
    FROM checklist.tickets t
    WHERE t.project_id = k.project_id AND t.id = k.id
    LIMIT 1
) t
