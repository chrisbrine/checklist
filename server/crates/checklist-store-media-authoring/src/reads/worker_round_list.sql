SELECT jsonb_build_object('id',m.id,'title',m.details->'title','state',m.state,'revision',m.revision,
       'type_id',m.type_id,'created_at',COALESCE(m.details->'created_at',to_jsonb(m.authored_at)),
       'task', CASE WHEN m.task_id IS NULL THEN 'null'::jsonb ELSE
           jsonb_build_object('id',m.task_id,'key',t.key) END,
       '_time',COALESCE(m.authored_at,'-infinity'::timestamptz)::text)
FROM checklist.media_records m LEFT JOIN checklist.tickets t
    ON (m.project_id,m.task_id)=(t.project_id,t.id) AND NOT t.purged
WHERE m.project_id=$1 AND m.family='media_round'
  AND m.state IN ('draft','open','closed','canceled','archived')
  AND (cardinality($2::text[])=0 OR m.state=ANY($2))
  AND ($3::text IS NULL OR m.task_id=$3)
  AND ($4::text IS NULL OR (COALESCE(m.authored_at,'-infinity'::timestamptz),m.id) > ($4::text::timestamptz,$5))
ORDER BY m.authored_at NULLS FIRST,m.id LIMIT $6
