-- O(1) typed event fence for ticket record reads (CL-921 / CL-864 T8).
-- Verifies parent target existence in the same statement so missing triages,
-- batches, or submissions return 404 before any 304 check or cursor parse.
-- $1 project_id, $2 event families, $3 owner visibility, $4 can_read_agents,
-- $5 target kind ('none'|'triage'|'batch'|'manifest'), $6 target object, $7 target item.
SELECT COALESCE(f.cursor_seq, 0),
       COALESCE(f.validator_seq, 0),
       COALESCE(f.event_count, 0),
       i.event_window_epoch,
       extract(epoch FROM transaction_timestamp())::bigint,
       COALESCE((
           SELECT sum(revision)::text
           FROM checklist.agents_scope_revision
           WHERE project_id = $1 AND family = 'sessions' AND $4
       ), '0')
FROM checklist.installation i
LEFT JOIN LATERAL (
    SELECT max(CASE WHEN $3 THEN owner_max_seq ELSE project_max_seq END) AS cursor_seq,
           max(max_seq) AS validator_seq,
           sum(event_count)::bigint AS event_count
    FROM checklist.event_fence_counters
    WHERE project_id = $1 AND project_id <> ''
      AND family = ANY($2::text[]) AND family <> ''
) f ON true
WHERE i.singleton
  AND ($5 <> 'triage' OR EXISTS (
      SELECT FROM checklist.triages g
      WHERE g.project_id = $1 AND g.id = $6
  ))
  AND ($5 <> 'batch' OR EXISTS (
      SELECT FROM checklist.batches b
      WHERE b.project_id = $1 AND b.id = $6
  ))
  AND ($5 <> 'manifest' OR EXISTS (
      SELECT FROM checklist.manifests m
      WHERE m.project_id = $1 AND m.task_id = $6 AND m.id = $7
  ))
