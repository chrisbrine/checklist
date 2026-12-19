SELECT tr.project_id, tr.id, tr.subject
FROM unnest($1::text[], $2::text[]) AS k(project_id, id)
CROSS JOIN LATERAL (
    SELECT tr.project_id::text AS project_id, tr.id::text AS id,
           jsonb_build_object('kind','triage','id',tr.id,'key',tr.key,'title',tr.name,'project_id',tr.project_id) AS subject
    FROM checklist.triages tr
    WHERE tr.project_id = k.project_id AND tr.id = k.id
    LIMIT 1
) tr
