SELECT project_id, generation, workspace_id, capabilities,
       project_revision, policy_revision, taxonomy_revision, project_archived
FROM (
  SELECT project_id, generation, workspace_id, capabilities,
         project_revision, policy_revision, taxonomy_revision, project_archived
  FROM (
    SELECT g.project_id::text, g.generation::bigint, g.workspace_id::text,
           g.capabilities::jsonb, p.revision::bigint AS project_revision,
           p.policy_revision::bigint, p.taxonomy_revision::bigint, p.archived AS project_archived
    FROM checklist.project_grants g
    JOIN checklist.projects p ON p.id = g.project_id
    WHERE g.issuer_id = $1 AND g.revoked_at IS NULL AND NOT p.archived
    ORDER BY g.capabilities ? 'events_read' DESC, p.created_at DESC, p.id
    LIMIT $2
  ) active_grants
  UNION ALL
  SELECT project_id, generation, workspace_id, capabilities,
         project_revision, policy_revision, taxonomy_revision, project_archived
  FROM (
    SELECT g.project_id::text, g.generation::bigint, g.workspace_id::text,
           g.capabilities::jsonb, p.revision::bigint AS project_revision,
           p.policy_revision::bigint, p.taxonomy_revision::bigint, p.archived AS project_archived
    FROM checklist.project_grants g
    JOIN checklist.projects p ON p.id = g.project_id
    WHERE $3::boolean AND g.issuer_id = $1 AND g.revoked_at IS NULL AND p.archived
    ORDER BY p.created_at DESC, p.id
    LIMIT $2
  ) archived_grants
) combined
ORDER BY project_id
