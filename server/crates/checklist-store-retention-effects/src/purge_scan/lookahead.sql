-- Closed tickets in project $1 that are already due or likely to become due
-- within $2 seconds based on ticket timestamps alone (no events partition scan).
-- Used only to pre-seed multi-ticket PurgeReceiptScan; actual eligibility is
-- still verified by due.sql under the sweep and fences.
SELECT t.id::text
FROM checklist.tickets t
JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
JOIN checklist.projects p ON p.id = t.project_id
WHERE t.project_id = $1
  AND p.closed_purge_enabled
  AND NOT t.purged
  AND t.closed_at IS NOT NULL
  AND t.updated_at IS NOT NULL
  AND s.category IN ('done', 'completed', 'canceled', 'cancelled')
  AND GREATEST(t.updated_at, COALESCE(t.close_activity_at, t.updated_at))
      + (p.closed_days * interval '24 hours')
      <= statement_timestamp() + ($2::bigint * interval '1 second')
ORDER BY t.id
LIMIT $3
