-- Shared by the bounded sweep, its locked recheck and the receipt lookahead.
-- Legacy Done rows have neither closure clock. Their exact UTC completion
-- must fall within the ticket lifetime, so updated_at also bounds its age.
WITH closed_tickets AS NOT MATERIALIZED (
    SELECT t.project_id,t.id,t.revision,t.updated_at,t.close_activity_at,
           p.closed_days,p.closed_purge_enabled,p.settings_revision,
           t.closed_at IS NOT NULL AND p.done_evidence_enabled
             AND s.category IN ('done','completed') AS evidence_enabled
    FROM checklist.tickets t
    JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
    JOIN checklist.projects p ON p.id=t.project_id
    WHERE t.project_id=$1 AND NOT t.purged
      AND s.category IN ('done','completed','canceled','cancelled')
      AND CASE
        WHEN t.closed_at IS NOT NULL THEN true
        WHEN p.closed_purge_enabled AND s.category IN ('done','completed')
          AND t.close_activity_at IS NULL AND isfinite(t.created_at) AND isfinite(t.updated_at)
          AND t.details->>'completed_at' ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}T([01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9]Z$'
          AND pg_input_is_valid(t.details->>'completed_at','timestamptz')
        THEN (t.details->>'completed_at')::timestamptz BETWEEN t.created_at AND t.updated_at
        ELSE false
      END
)
