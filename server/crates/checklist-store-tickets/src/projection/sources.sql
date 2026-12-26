WITH req AS (
    SELECT DISTINCT project_id, task_id
    FROM unnest($1::text[], $2::text[]) AS r(project_id, task_id)
), active AS (
    SELECT e.project_id, e.id, e.task_id, e.provider_id, e.external_key, e.short_ref,
           CASE WHEN e.normalized_state IN ('resolved', 'ignored') THEN 'closed'
                ELSE e.normalized_state END AS normalized_state,
           e.state_label, e.url, e.visibility, e.observed_at,
           row_number() OVER (
               PARTITION BY e.project_id, e.task_id
               ORDER BY (e.relation_kind <> 'imported'), e.id
           ) AS rn,
           count(*) OVER (PARTITION BY e.project_id, e.task_id) AS item_count
    FROM req
    JOIN checklist.external_items e
      ON e.project_id = req.project_id
     AND e.task_id = req.task_id
     AND e.disposition IN ('imported', 'linked')
), latest_actions AS (
    SELECT DISTINCT ON (a.project_id, a.task_id, a.external_item_id)
           a.project_id, a.task_id, a.external_item_id, a.state
    FROM req
    JOIN checklist.integration_actions a
      ON a.project_id = req.project_id
     AND a.task_id = req.task_id
    ORDER BY a.project_id, a.task_id, a.external_item_id, a.created_at DESC, a.id DESC
), failed_tasks AS (
    SELECT DISTINCT la.project_id, la.task_id
    FROM latest_actions la
    JOIN active act
      ON act.project_id = la.project_id
     AND act.task_id = la.task_id
     AND act.id = la.external_item_id
    WHERE la.state = 'failed'
)
SELECT a.project_id::text, a.task_id::text, jsonb_build_object(
    'provider_id', a.provider_id,
    'provider_name', CASE a.provider_id
        WHEN 'github' THEN 'GitHub'
        WHEN 'sentry' THEN 'Sentry'
        WHEN 'gitea' THEN 'Gitea'
        ELSE a.provider_id END,
    'category', CASE a.provider_id
        WHEN 'github' THEN 'code_host'
        WHEN 'gitea' THEN 'code_host'
        WHEN 'sentry' THEN 'error_monitor'
        ELSE 'issue_tracker' END,
    'short_ref', a.short_ref,
    'external_key', a.external_key,
    'normalized_state', a.normalized_state,
    'state_label', a.state_label,
    'url', a.url,
    'visibility', a.visibility,
    'observed_at', a.observed_at,
    'more_count', GREATEST(a.item_count - 1, 0)::int,
    'update_failed', (ft.task_id IS NOT NULL)
)
FROM active a
LEFT JOIN failed_tasks ft ON ft.project_id = a.project_id AND ft.task_id = a.task_id
WHERE a.rn = 1
