SELECT a.id::text, a.task_id::text, a.revision::bigint, a.artifact_id::text, a.name, a.mode,
       encode(a.sha256, 'hex') AS sha256
FROM checklist.attachments a
WHERE a.project_id = $1::text AND a.task_id = ANY($2::text[]) AND NOT a.unlinked AND a.availability = 'available'
ORDER BY a.created_at DESC, a.id DESC LIMIT 200
