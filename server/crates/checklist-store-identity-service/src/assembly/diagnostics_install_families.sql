SELECT family, count(*)::bigint
FROM (
    SELECT family FROM checklist.workflow_records
    UNION ALL
    SELECT family FROM checklist.media_records
) records
GROUP BY family
