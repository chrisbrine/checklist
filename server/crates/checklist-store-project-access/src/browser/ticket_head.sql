-- O(1) ticket head fence from `event_fence_counters` (CL-691 B3). $1 project.
SELECT COALESCE((SELECT max(project_max_seq)
    FROM checklist.event_fence_counters
    WHERE project_id=$1 AND project_id<>''
      AND family=ANY('{task,status,project}'::text[])),0),
    event_window_epoch,extract(epoch from statement_timestamp())::bigint
FROM checklist.installation WHERE singleton
