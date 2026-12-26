WITH matched_items AS (
    SELECT e.project_id, e.task_id, e.id
    FROM checklist.external_items e
    WHERE e.project_id = ANY($1::text[])
      AND e.disposition IN ('imported', 'linked')
      AND e.task_id IS NOT NULL
      AND ($2::text IS NULL OR e.provider_id = $2::text)
      AND (
          $3::text IS NULL
          OR ($3::text = 'open' AND e.normalized_state = 'open')
          OR ($3::text = 'closed' AND e.normalized_state IN ('closed', 'resolved', 'ignored'))
          OR $3::text = 'update_failed'
      )
), latest_actions AS (
    SELECT DISTINCT ON (a.project_id, a.task_id, a.external_item_id)
           a.project_id, a.task_id, a.external_item_id, a.state
    FROM checklist.integration_actions a
    WHERE $3::text = 'update_failed'
      AND a.project_id = ANY($1::text[])
    ORDER BY a.project_id, a.task_id, a.external_item_id, a.created_at DESC, a.id DESC
)
SELECT DISTINCT m.project_id::text, m.task_id::text
FROM matched_items m
LEFT JOIN latest_actions la
  ON $3::text = 'update_failed'
 AND la.project_id = m.project_id
 AND la.task_id = m.task_id
 AND la.external_item_id = m.id
WHERE $3::text IS DISTINCT FROM 'update_failed' OR la.state = 'failed'
