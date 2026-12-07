jsonb_build_object('grant_generation', scope.generation) ||
CASE
    WHEN icon.reference IS NOT NULL THEN jsonb_build_object('icon_asset',
        COALESCE(saved.asset, '{}'::jsonb) || icon.reference)
    WHEN saved.asset IS NOT NULL THEN jsonb_build_object('icon_asset',
        (saved.asset - 'object_id' - 'object_version') || '{"availability":"unavailable"}'::jsonb)
    ELSE '{}'::jsonb
END
FROM checklist.projects
JOIN unnest($1::text[], $2::bigint[]) AS scope(project, generation) ON scope.project=projects.id
CROSS JOIN LATERAL (
    SELECT CASE WHEN jsonb_typeof(details->'icon_asset')='object' THEN details->'icon_asset' END AS asset
) saved
LEFT JOIN LATERAL (
    SELECT CASE WHEN count(*)=1 THEN jsonb_agg(jsonb_build_object(
        'object_id', candidate.id, 'object_version', candidate.object_version,
        'sha256', encode(candidate.sha256, 'hex'), 'availability', 'available'))->0 END AS reference
    FROM (
        SELECT o.id,o.object_version,o.sha256
        FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
        WHERE r.project_id=projects.id AND r.ref_id=projects.id AND r.ref_kind='project'
          AND r.representation='icon' AND r.ticket_id IS NULL AND r.active
          AND o.project_id=projects.id AND o.ticket_id IS NULL AND o.kind='project_icon'
          AND o.state='available' AND o.bucket_role='managed' AND o.provider_version IS NULL AND o.size>0
        LIMIT 2
    ) candidate
) icon ON true
ORDER BY storage_order LIMIT 10001
