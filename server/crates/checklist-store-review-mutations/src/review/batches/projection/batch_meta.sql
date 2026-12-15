SELECT b.id,
    (SELECT details || jsonb_build_object('id',id,'project_id',project_id,'revision',revision,'created_at',created_at)
     FROM checklist.workflow_records
     WHERE project_id=$1 AND family='batch_claim' AND parent_id=b.id ORDER BY id LIMIT 1),
    (SELECT details || jsonb_build_object('id',id,'project_id',project_id,'revision',revision,'created_at',created_at)
     FROM checklist.workflow_records
     WHERE project_id=$1 AND family='batch_disposition' AND parent_id=b.id ORDER BY id LIMIT 1),
    EXISTS(SELECT 1 FROM checklist.attempts WHERE project_id=$1 AND details->>'batch_id'=b.id)
FROM unnest($2::text[]) WITH ORDINALITY AS b(id,ord)
ORDER BY b.ord
