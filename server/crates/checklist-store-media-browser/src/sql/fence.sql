-- O(1) media event fence from event_fence_counters (ticket/object events omitted on purpose).
SELECT COALESCE(f.cursor_seq, 0),
       COALESCE(f.validator_seq, 0),
       COALESCE(f.event_count, 0),
       i.event_window_epoch,
       extract(epoch FROM transaction_timestamp())::bigint
FROM checklist.installation i
LEFT JOIN LATERAL (
    SELECT max(owner_max_seq) AS cursor_seq,
           max(max_seq) AS validator_seq,
           sum(event_count)::bigint AS event_count
    FROM checklist.event_fence_counters
    WHERE project_id = $1 AND project_id <> ''
      AND family = ANY($2::text[]) AND family <> ''
) f ON true
WHERE i.singleton
