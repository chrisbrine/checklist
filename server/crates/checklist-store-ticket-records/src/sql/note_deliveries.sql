-- Visible delivery rows for one already-verified visible message (CL-921 / CL-864 T8).
-- Omits invalid delivery records and sessions that no owner view shows (not in session_projects).
-- $1 project_id, $2 message_id, $3 can_read_agents, $4 limit+1, $5 offset.
SELECT d.id::text AS id,
       d.message_id::text AS message_id,
       CASE WHEN $3 THEN NULLIF(COALESCE(
           NULLIF(d.details->>'label', ''),
           NULLIF(s.details->>'label', ''),
           NULLIF(ars.item->>'label', '')
       ), '') END AS recipient,
       NULLIF(d.recipient_role, '') AS role,
       d.state AS state,
       to_char(d.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS created_at,
       COALESCE(
           NULLIF(d.details->>'queued_at', ''),
           to_char(d.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')
       ) AS queued_at,
       CASE WHEN d.acknowledged_at IS NOT NULL
            THEN to_char(d.acknowledged_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS acknowledged_at,
       NULLIF(d.details->>'addressed_at', '') AS addressed_at,
       NULLIF(d.details->>'waived_at', '') AS waived_at,
       d.hook_state AS hook_state,
       NULLIF(d.details->>'hook_route', '') AS hook_route,
       NULLIF(d.details->>'hook_written_at', '') AS hook_written_at,
       NULLIF(d.details->>'hook_reason', '') AS hook_reason,
       NULLIF(d.details->>'fenced_at', '') AS fenced_at,
       CASE WHEN d.updated_at IS NOT NULL
            THEN to_char(d.updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS updated_at,
       (d.details ? 'native_closure_ref') AS has_native_closure,
       (d.details ? 'owner_disconnect_ref') AS has_owner_disconnect,
       NULLIF(d.details->>'reaction', '') AS reaction,
       COALESCE(d.details->'route_receipts', '[]'::jsonb) AS route_receipts,
       d.details->'last_route_receipt' AS last_route_receipt
FROM checklist.deliveries d
JOIN checklist.sessions s ON s.id = d.recipient_session_id
JOIN checklist.session_projects sp
  ON sp.project_id = d.project_id AND sp.session_id = d.recipient_session_id
LEFT JOIN checklist.agents_roster_sessions ars
  ON ars.project_id = d.project_id AND ars.session_id = d.recipient_session_id
WHERE d.project_id = $1 AND d.message_id = $2
  AND NOT COALESCE(d.details->'canonical_record_invalid' = 'true'::jsonb, false)
ORDER BY d.created_at ASC, d.id ASC
LIMIT $4 OFFSET $5
