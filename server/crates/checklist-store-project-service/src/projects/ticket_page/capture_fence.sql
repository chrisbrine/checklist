-- O(1) board capture fence from `event_fence_counters` (CL-695 / CL-691 B3),
-- avoiding per-partition scans of `checklist.events`.
-- $1 projects.
SELECT GREATEST(
    COALESCE((SELECT max(max_seq) FROM checklist.event_fence_counters
              WHERE project_id = ANY($1::text[]) AND project_id <> '' AND family = ''), 0),
    COALESCE((SELECT max_seq FROM checklist.event_fence_counters
              WHERE project_id = '' AND family = ''), 0)),
    event_window_epoch,
    extract(epoch FROM statement_timestamp())::bigint,
    COALESCE(pg_collation_actual_version('checklist.ticket_search_default'::regcollation), 'unknown')
FROM checklist.installation WHERE singleton
