-- O(1) typed event fence from `event_fence_counters` (CL-691 B3), avoiding per-partition
-- scans of `checklist.events`.
-- $1 projects, $2 entity kinds, $3 owner visibility, $4 agent families, $5 agent selector.
SELECT COALESCE((SELECT max(CASE WHEN $3 THEN owner_max_seq ELSE project_max_seq END)
    FROM checklist.event_fence_counters
    WHERE project_id=ANY($1::text[]) AND project_id<>''
      AND family=ANY($2::text[]) AND family<>''),0),
    event_window_epoch,extract(epoch FROM transaction_timestamp())::bigint,
    COALESCE((SELECT sum(revision)::text FROM checklist.agents_scope_revision
      WHERE project_id=ANY($1::text[]) AND family=ANY($4::text[])
        AND ($5::text IS NULL OR selector=$5 OR family='computers')),'0')
FROM checklist.installation WHERE singleton
