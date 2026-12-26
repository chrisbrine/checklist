), source_items AS MATERIALIZED (
    SELECT e.project_id, e.task_id, e.id, e.provider_id, e.normalized_state
    FROM checklist.external_items e
    WHERE e.project_id = ANY($1::text[])
      AND e.disposition IN ('imported', 'linked')
      AND e.task_id IS NOT NULL
), failed_items AS MATERIALIZED (
    SELECT DISTINCT la.project_id, la.task_id, la.external_item_id
    FROM (
        SELECT DISTINCT ON (a.project_id, a.task_id, a.external_item_id)
               a.project_id, a.task_id, a.external_item_id, a.state
        FROM checklist.integration_actions a
        WHERE (($2::jsonb)->>'external_state' = 'update_failed')
          AND a.project_id = ANY($1::text[])
        ORDER BY a.project_id, a.task_id, a.external_item_id, a.created_at DESC, a.id DESC
    ) la
    WHERE la.state = 'failed'
), source_matched AS MATERIALIZED (
    SELECT DISTINCT si.project_id, si.task_id
    FROM source_items si
    LEFT JOIN failed_items fi
      ON (($2::jsonb)->>'external_state' = 'update_failed')
     AND fi.project_id = si.project_id
     AND fi.task_id = si.task_id
     AND fi.external_item_id = si.id
    WHERE ((($2::jsonb)->>'source_provider') IS NULL
           OR (($2::jsonb)->>'source_provider') = 'all'
           OR si.provider_id = ($2::jsonb)->>'source_provider')
      AND ((($2::jsonb)->>'external_state') IS NULL
           OR (($2::jsonb)->>'external_state') = 'all'
           OR ((($2::jsonb)->>'external_state') = 'open' AND si.normalized_state = 'open')
           OR ((($2::jsonb)->>'external_state') = 'closed' AND si.normalized_state IN ('closed', 'resolved', 'ignored'))
           OR ((($2::jsonb)->>'external_state') = 'update_failed' AND fi.external_item_id IS NOT NULL))
), linked_any AS MATERIALIZED (
    SELECT DISTINCT project_id, task_id FROM source_items
), surface AS MATERIALIZED (
