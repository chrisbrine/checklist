  ),
  'related', COALESCE((
    SELECT jsonb_agg(jsonb_build_object(
      'id', rt_id, 'project_id', orig.project_id, 'key', rt_key, 'title', rt_title,
      'status_name', rs_name, 'status_category', rs_cat
    ) ORDER BY rt_key COLLATE checklist.ticket_label_order, rt_id)
    FROM (
      SELECT rt_id, rt_key, rt_title, rs_name, rs_cat
      FROM (
        SELECT DISTINCT ON (rt.id) rt.id AS rt_id, rt.key AS rt_key, rt.title AS rt_title,
               COALESCE(rs.name, 'Unknown') AS rs_name,
               checklist.ticket_counter_category(rt.readiness, rs.category) AS rs_cat
        FROM (
          SELECT elem->>'task_id' AS ref_id
          FROM jsonb_array_elements(
            CASE WHEN jsonb_typeof(orig.details->'related_tickets') = 'array'
                 THEN orig.details->'related_tickets' ELSE '[]'::jsonb END
          ) elem
          UNION
          SELECT elem #>> '{}' AS ref_id
          FROM jsonb_array_elements(
            CASE WHEN jsonb_typeof(orig.details->'related_task_ids') = 'array'
                 THEN orig.details->'related_task_ids' ELSE '[]'::jsonb END
          ) elem
        ) refs
        JOIN checklist.tickets rt ON (rt.project_id, rt.id) = (orig.project_id, refs.ref_id)
        LEFT JOIN checklist.statuses rs ON (rs.project_id, rs.id) = (rt.project_id, rt.status_id)
        WHERE refs.ref_id IS NOT NULL AND NOT rt.trashed AND NOT rt.purged
        ORDER BY rt.id
      ) visible_rel
      ORDER BY rt_key COLLATE checklist.ticket_label_order, rt_id
      LIMIT 50
    ) bounded
  ), '[]'::jsonb)
)
FROM checklist.messages orig
WHERE orig.project_id = $1 AND orig.id = ANY($2::text[])
