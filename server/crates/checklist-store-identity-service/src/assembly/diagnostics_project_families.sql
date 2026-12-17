SELECT family, count(*)::bigint
FROM (
    SELECT family FROM checklist.workflow_records WHERE project_id = $1
    UNION ALL
    SELECT family FROM checklist.media_records WHERE project_id = $1
) records
GROUP BY family
