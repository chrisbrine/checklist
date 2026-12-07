SELECT jsonb_build_object('evidence',earlier.details->'evidence',
    'inspection_snapshots',earlier.details->'inspection_snapshots','created_at',earlier.created_at)
FROM checklist.manifests target
JOIN checklist.manifests earlier ON (target.project_id,target.task_id)=(earlier.project_id,earlier.task_id)
    AND (earlier.created_at,earlier.id)<(target.created_at,target.id)
WHERE (target.project_id,target.task_id,target.id)=($1::text,$2::text,$3::text)
    AND jsonb_typeof(earlier.details->'evidence'->'artifact_refs')='array'
ORDER BY earlier.created_at DESC,earlier.id DESC LIMIT $4
