UPDATE checklist.findings f
SET revision = f.revision + 1,
    state = u.disposition,
    latest_resolution_id = u.resolution_id,
    details = f.details || jsonb_build_object(
        'latest_resolution_id', u.resolution_id::text,
        'resolved_on_manifest_id', u.manifest_id::text
    )
FROM unnest($3::text[], $4::text[], $5::text[], $6::text[])
     AS u(finding_id, disposition, resolution_id, manifest_id)
WHERE f.project_id = $1 AND f.task_id = $2 AND f.id = u.finding_id AND f.state = 'open'
