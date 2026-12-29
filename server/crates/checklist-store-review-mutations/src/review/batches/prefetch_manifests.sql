SELECT id::text,
       jsonb_build_object(
           'id', id, 'task_id', task_id, 'revision', revision, 'digest', encode(digest, 'hex')
       )
FROM checklist.manifests
WHERE project_id = $1 AND id = ANY($2::text[])
