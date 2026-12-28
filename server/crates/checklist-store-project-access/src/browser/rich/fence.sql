-- O(1) typed event fence from `event_fence_counters` (CL-691 B3 / CL-694 / CL-913), avoiding
-- per-partition scans of `checklist.events` and keeping paged cursors ($2) separate from
-- validator-only invalidation families ($12) for validator-first 304s.
-- $1 projects, $2 cursor entity kinds, $3 owner visibility, $4 agent families, $5 agent selector,
-- $8 agent-read projects, $9 detail-read projects, $10 gate session, $11 gate notes/files,
-- $12 validator entity kinds (superset of $2), $13 gate requests, $14 needs-you projects,
-- $15 ticket-readable work projects (NULL outside the Agents work view).
SELECT COALESCE(f.cursor_seq, 0),
       COALESCE(f.validator_seq, 0),
       COALESCE(f.event_count, 0),
       i.event_window_epoch,
       extract(epoch FROM transaction_timestamp())::bigint,
       COALESCE((SELECT sum(revision)::text FROM checklist.agents_scope_revision
         WHERE project_id=ANY($1::text[]) AND family=ANY($4::text[]) AND (NOT $10 OR project_id=ANY($8::text[]))
           AND ($5::text IS NULL OR selector=$5 OR family='computers'
                OR (family='sessions' AND 'received'=ANY($4::text[])))),'0')
FROM checklist.installation i
LEFT JOIN LATERAL (
    SELECT max(CASE WHEN family=ANY($2::text[])
                    THEN CASE WHEN $3 THEN owner_max_seq ELSE project_max_seq END END) AS cursor_seq,
           max(max_seq) AS validator_seq,
           sum(event_count)::bigint AS event_count
    FROM checklist.event_fence_counters
    WHERE project_id=ANY($1::text[]) AND project_id<>''
      AND (NOT $10 OR family<>'session' OR project_id=ANY($8::text[]))
      AND (NOT $11 OR family NOT IN ('message','delivery','conversation','attachment','object') OR project_id=ANY($9::text[]))
      AND (NOT $13 OR family NOT IN ('request','human_request') OR project_id=ANY($14::text[]))
      AND ($15::text[] IS NULL OR family NOT IN ('task','ticket','triage','group','attempt')
           OR project_id=ANY($15))
      AND family=ANY($12::text[]) AND family<>''
) f ON true
WHERE i.singleton
