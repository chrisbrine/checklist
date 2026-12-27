-- Frozen batches for one Triage (CL-921 / CL-864 T8; prefixed by batch_summary_cols.sql).
-- $1 project_id, $2 triage_id, $3 limit+1, $4 offset.
FROM checklist.batches b
LEFT JOIN LATERAL (
    SELECT count(*)::bigint AS total,
           count(*) FILTER (WHERE st.category IN ('done', 'completed', 'canceled', 'cancelled'))::bigint AS completed_count
    FROM checklist.batch_members bm
    LEFT JOIN checklist.tickets t ON (t.project_id, t.id) = (bm.project_id, bm.task_id)
    LEFT JOIN checklist.statuses st ON (st.project_id, st.id) = (t.project_id, t.status_id)
    WHERE bm.project_id = b.project_id AND bm.batch_id = b.id
) mem ON true
LEFT JOIN LATERAL (
    SELECT w.id, w.created_at
    FROM checklist.workflow_records w
    WHERE w.project_id = b.project_id AND w.family = 'batch_claim' AND w.parent_id = b.id
    ORDER BY w.id
    LIMIT 1
) claim ON true
LEFT JOIN LATERAL (
    SELECT w.state, w.created_at
    FROM checklist.workflow_records w
    WHERE w.project_id = b.project_id AND w.family = 'batch_disposition' AND w.parent_id = b.id
    ORDER BY w.id
    LIMIT 1
) disp ON true
LEFT JOIN LATERAL (
    SELECT count(*)::bigint AS total_count,
           count(*) FILTER (WHERE a.state = 'active')::bigint AS active_count,
           max(CASE WHEN a.state = 'submitted' THEN a.ended_at END) AS latest_submitted,
           max(a.ended_at) AS latest_ended
    FROM checklist.attempts a
    WHERE a.project_id = b.project_id AND a.details ? 'batch_id' AND a.details->>'batch_id' = b.id
) att ON true
WHERE b.project_id = $1 AND b.triage_id = $2
ORDER BY b.created_at DESC NULLS LAST, b.id DESC
LIMIT $3 OFFSET $4
