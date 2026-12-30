-- Unfiltered owner count for one monthly partition window [start_at, end_at).
-- Pure Index Only Scan over events_project_activity_idx (project_id, occurred_at, seq).
-- $1 projects, $2 floor, $3 head, $4 start_at, $5 end_at.
SELECT count(*)::bigint
FROM unnest($1::text[]) AS allowed(project_id)
CROSS JOIN LATERAL (
    SELECT ev.seq
    FROM checklist.events ev
    WHERE ev.project_id = allowed.project_id
      AND ev.project_id IS NOT NULL
      AND ev.visibility IN ('project', 'owner', 'session', 'conversation')
      AND ev.occurred_at >= $4::timestamptz
      AND ev.occurred_at < $5::timestamptz
    OFFSET 0
) e
WHERE e.seq > $2::bigint AND e.seq <= $3::bigint
