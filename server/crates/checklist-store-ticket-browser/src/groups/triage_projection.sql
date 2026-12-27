jsonb_build_object(
  'id', g.id, 'project_id', g.project_id, 'key', g.key, 'name', g.name,
  'purpose', COALESCE(g.details->>'purpose', ''), 'revision', g.revision::text,
  'archived', g.archived, 'member_count', members.total::text,
  'status_state', CASE WHEN members.total = 0 THEN 'empty'
    WHEN members.uniform THEN 'uniform' ELSE 'mixed' END,
  'status_name', CASE WHEN members.uniform THEN members.label END,
  'orchestrator', orch.orchestrator,
  'status_counts', COALESCE(counts.list, '[]'::jsonb),
  'orchestration', orch.orchestration,
  'created_at', g.created_at
)
