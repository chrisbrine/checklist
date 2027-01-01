-- Closed tickets in project $1 that are already due or likely to become due
-- within $2 seconds based on ticket timestamps alone (no events partition scan).
-- Used only to pre-seed multi-ticket PurgeReceiptScan; actual eligibility is
-- still verified by due.sql under the sweep and fences.
SELECT t.id::text
FROM closed_tickets t
WHERE t.closed_purge_enabled
  AND t.updated_at IS NOT NULL
  AND GREATEST(t.updated_at, COALESCE(t.close_activity_at, t.updated_at))
      + (t.closed_days * interval '24 hours')
      <= statement_timestamp() + ($2::bigint * interval '1 second')
-- First prepare the next tickets in sweep order. Fill any remaining
-- capacity with earlier tickets that may be due after wraparound.
ORDER BY (t.id <= $4::text COLLATE "C"), t.id
LIMIT $3
