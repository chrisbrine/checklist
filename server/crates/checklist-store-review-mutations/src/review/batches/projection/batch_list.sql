SELECT b.details || jsonb_build_object(
    'id',b.id,'project_id',b.project_id,'revision',b.revision,'phase',b.phase,
    'policy_revision',b.policy_revision,'triage_id',b.triage_id,'triage_revision',b.triage_revision,
    'digest',encode(b.digest,'hex'),
    'members',COALESCE((
        SELECT jsonb_agg(m.snapshot ORDER BY m.ordinal)
        FROM checklist.batch_members m
        WHERE m.project_id=b.project_id AND m.batch_id=b.id
    ),'[]'::jsonb))
FROM checklist.batches b
WHERE b.project_id=$1 AND ($2::text IS NULL OR b.triage_id=$2)
ORDER BY b.created_at,b.id
