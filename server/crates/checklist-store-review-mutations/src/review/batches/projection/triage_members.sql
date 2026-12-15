SELECT jsonb_build_object('id',g.id,'key',g.key,'name',g.name,'revision',g.revision),
    COALESCE((
        SELECT array_agg(m.task_id::text ORDER BY m.joined_at,m.id)
        FROM checklist.triage_memberships m
        WHERE m.project_id=g.project_id AND m.triage_id=g.id AND m.exited_at IS NULL
    ),ARRAY[]::text[])
FROM checklist.triages g
WHERE g.project_id=$1 AND g.id=$2
