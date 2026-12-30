AS search_fits,
COALESCE((SELECT jsonb_agg(
  jsonb_build_object('category', category, 'count', count::text) ORDER BY category)
  FROM (SELECT COALESCE(display_category, 'unknown') category, count(*) count
        FROM styled GROUP BY display_category) groups), '[]'::jsonb) AS categories,
COALESCE((SELECT jsonb_agg(jsonb_build_object('project_id', project_id, 'triage_id', triage_id, 'counts', counts))
  FROM (SELECT project_id, triage_id, jsonb_agg(jsonb_build_object(
    'category', cat, 'name', name, 'count', cnt::text) ORDER BY
    CASE lower(cat)
      WHEN 'active' THEN 0 WHEN 'in_progress' THEN 0 WHEN 'working' THEN 0
      WHEN 'review' THEN 1 WHEN 'in_review' THEN 1 WHEN 'ready' THEN 2 WHEN 'queued' THEN 3
      WHEN 'blocked' THEN 4 WHEN 'parked' THEN 5 WHEN 'draft' THEN 6
      WHEN 'done' THEN 7 WHEN 'completed' THEN 7 WHEN 'canceled' THEN 8 WHEN 'cancelled' THEN 8
      ELSE 99 END, name) AS counts
    FROM (SELECT project_id, triage_id, COALESCE(category, 'unknown') AS cat,
                 COALESCE(status_name, '') AS name, count(*) AS cnt
          FROM matching WHERE triage_id IS NOT NULL AND $6::boolean
          GROUP BY project_id, triage_id, COALESCE(category, 'unknown'), COALESCE(status_name, '')) mc
    GROUP BY project_id, triage_id) grouped), '[]'::jsonb) AS matched_counts
