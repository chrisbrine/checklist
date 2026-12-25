, shown AS (
    SELECT id FROM matched_items
    WHERE cardinality($10::text[]) = 0 OR disposition = ANY($10::text[])
)
SELECT true AS round_exists,
       (SELECT valid FROM schema_check) AS schema_valid,
       ($5::text IS NULL OR EXISTS (SELECT 1 FROM same_target)) AS same_as_found,
       ($11::text IS NULL OR EXISTS (SELECT 1 FROM listed WHERE id = $11)) AS item_found,
       ($11::text IS NOT NULL AND EXISTS (SELECT 1 FROM shown WHERE id = $11)) AS item_shown,
       (SELECT count(*)::bigint FROM matched_items) AS total,
       (SELECT count(*)::bigint FROM shown) AS shown_count,
       (SELECT count(*) FILTER (WHERE disposition = 'pending')::bigint FROM matched_items) AS pending,
       (SELECT count(*) FILTER (WHERE disposition = 'accepted')::bigint FROM matched_items) AS accepted,
       (SELECT count(*) FILTER (WHERE disposition = 'changes_requested')::bigint FROM matched_items) AS changes_requested,
       (SELECT count(*) FILTER (WHERE disposition = 'needs_look')::bigint FROM matched_items) AS needs_look,
       (SELECT count(*) FILTER (WHERE disposition = 'stale')::bigint FROM matched_items) AS stale,
       (SELECT count(*) FILTER (WHERE disposition = 'excluded')::bigint FROM matched_items) AS excluded
FROM round_ctx
