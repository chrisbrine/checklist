-- O(1) ticket head fence from `event_fence_counters` (CL-691 B3 / CL-694). $1 project.
SELECT COALESCE(f.cursor_seq, 0),
       COALESCE(f.validator_seq, 0),
       COALESCE(f.event_count, 0),
       i.event_window_epoch,
       extract(epoch from statement_timestamp())::bigint
FROM checklist.installation i
LEFT JOIN LATERAL (
    SELECT max(project_max_seq) AS cursor_seq,
           max(max_seq) AS validator_seq,
           sum(event_count)::bigint AS event_count
    FROM checklist.event_fence_counters
    WHERE project_id=$1 AND project_id<>''
      AND family=ANY('{task,ticket,status,project,taxonomy,import_receipt}'::text[])
) f ON true
WHERE i.singleton
