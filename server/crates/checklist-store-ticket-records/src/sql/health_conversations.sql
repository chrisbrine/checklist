-- Conversations attached to one ticket via task_session links or attempts (CL-921 / CL-864 T8).
-- Starts from ticket-scoped indexes (`workflow_records_scope_idx`, `attempts_ticket_idx`) then PK joins.
-- $1 project_id, $2 task_id, $3 can_read_agents.
WITH linked AS (
    SELECT w.parent_id AS session_id,
           NULLIF(w.details->>'role', '') AS role,
           1 AS rank
    FROM checklist.workflow_records w
    WHERE w.project_id = $1 AND w.family = 'task_session'
      AND w.task_id = $2 AND w.parent_id IS NOT NULL
    UNION ALL
    SELECT a.session_id,
           CASE a.phase
               WHEN 'implementation' THEN 'implementer'
               WHEN 'review' THEN 'reviewer'
               ELSE NULLIF(a.phase, '') END AS role,
           CASE WHEN a.state = 'active' THEN 0 ELSE 2 END AS rank
    FROM checklist.attempts a
    WHERE a.project_id = $1 AND a.task_id = $2 AND a.session_id IS NOT NULL
),
dedup AS (
    SELECT DISTINCT ON (session_id) session_id, role, rank
    FROM linked
    ORDER BY session_id, rank ASC
)
SELECT CASE WHEN $3 THEN NULLIF(COALESCE(
           NULLIF(left(s.details->>'label', 128), ''),
           NULLIF(left(ars.item->>'label', 128), '')
       ), '') END AS label,
       left(s.provider, 64) AS provider,
       COALESCE(d.role, NULLIF(s.details->>'role', '')) AS role,
       CASE WHEN sp.status = 'owner_disconnected' AND s.state = 'fenced' THEN 'revoked'
            WHEN s.ended_at IS NOT NULL THEN 'ended'
            ELSE left(COALESCE(NULLIF(ars.item->>'state', ''), s.state), 64) END AS lifecycle,
       CASE WHEN ars.item->>'observation_state' = 'observed' THEN 'observed' ELSE 'unknown' END AS observation
FROM dedup d
JOIN checklist.sessions s ON s.id = d.session_id
JOIN checklist.session_projects sp ON sp.project_id = $1 AND sp.session_id = s.id
LEFT JOIN checklist.agents_roster_sessions ars ON ars.project_id = $1 AND ars.session_id = s.id
ORDER BY d.rank ASC, (s.ended_at IS NULL) DESC, s.last_seen DESC NULLS LAST, s.id ASC
LIMIT 100
