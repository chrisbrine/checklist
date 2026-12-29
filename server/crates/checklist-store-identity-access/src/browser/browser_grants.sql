SELECT project_id, project_revision, policy_revision, taxonomy_revision, project_archived
FROM (
  SELECT project_id, project_revision, policy_revision, taxonomy_revision, project_archived
  FROM (
    SELECT p.id::text AS project_id,
           p.revision::bigint AS project_revision,
           p.policy_revision::bigint,
           p.taxonomy_revision::bigint,
           p.archived AS project_archived
    FROM checklist.projects p
    WHERE NOT p.archived
    ORDER BY p.created_at DESC, p.id
    LIMIT $1
  ) active_projects
  UNION ALL
  SELECT project_id, project_revision, policy_revision, taxonomy_revision, project_archived
  FROM (
    SELECT p.id::text AS project_id,
           p.revision::bigint AS project_revision,
           p.policy_revision::bigint,
           p.taxonomy_revision::bigint,
           p.archived AS project_archived
    FROM checklist.projects p
    WHERE $2::boolean AND p.archived
    ORDER BY p.created_at DESC, p.id
    LIMIT $1
  ) archived_projects
) combined
ORDER BY project_id
