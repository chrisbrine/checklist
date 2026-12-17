-- O(1) board capture fence from `event_fence_counters` (CL-691 B3 / CL-694 / CL-695),
-- reading only `event_fence_counters_all_family_idx` (0 event partitions touched).
-- $1 projects.
SELECT COALESCE(f.max_seq, 0),
       COALESCE(f.event_count, 0),
       i.event_window_epoch,
       extract(epoch from statement_timestamp())::bigint,
       COALESCE(pg_collation_actual_version('checklist.ticket_search_default'::regcollation),'unknown'),
       COALESCE((SELECT sum(revision)::text FROM checklist.agents_scope_revision
         WHERE project_id=ANY($1::text[])), '0')
FROM checklist.installation i
LEFT JOIN LATERAL (
    SELECT max(max_seq) AS max_seq,
           sum(event_count)::bigint AS event_count
    FROM checklist.event_fence_counters
    WHERE family = '' AND project_id = ANY(array_append($1::text[], ''))
) f ON true
WHERE i.singleton
