-- Triage membership stay intervals for one Triage (CL-921 / CL-864 T8).
-- $1 project_id, $2 triage_id, $3 optional state ('current'|'past'),
-- $4 can_read_agents, $5 limit+1, $6 offset.
SELECT m.id::text AS id,
       m.project_id::text AS project_id,
       m.triage_id::text AS triage_id,
       to_char(m.joined_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS joined_at,
       NULLIF(m.details->>'join_reason', '') AS join_reason,
       CASE WHEN m.exited_at IS NOT NULL
            THEN to_char(m.exited_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS exited_at,
       COALESCE(NULLIF(m.exit_reason, ''), NULLIF(m.details->'exit'->>'reason', '')) AS exit_reason,
       CASE WHEN $4 THEN NULLIF(COALESCE(
           NULLIF(m.details->>'actor_display', ''),
           CASE WHEN m.actor IN ('owner', 'human') THEN 'Owner'
                WHEN m.actor = 'system' THEN 'Checklist'
                ELSE COALESCE(ib.label, NULLIF(m.actor, '')) END
       ), '') END AS actor,
       t.id::text AS ticket_id,
       t.key::text AS ticket_key,
       t.title AS ticket_title,
       st.name AS ticket_status_name,
       st.category AS ticket_status_category
FROM checklist.triage_memberships m
LEFT JOIN checklist.tickets t
  ON (t.project_id, t.id) = (m.project_id, m.task_id)
  AND NOT t.trashed AND NOT t.purged
LEFT JOIN checklist.statuses st
  ON (st.project_id, st.id) = (t.project_id, t.status_id)
LEFT JOIN LATERAL (
    SELECT NULLIF(i.display_label, '') AS label
    FROM checklist.issuer_bindings i
    WHERE $4 AND m.actor IS NOT NULL AND i.principal = m.actor
    ORDER BY i.created_at DESC, i.id
    LIMIT 1
) ib ON true
WHERE m.project_id = $1 AND m.triage_id = $2
  AND ($3::text IS NULL
       OR ($3 = 'current' AND m.exited_at IS NULL)
       OR ($3 = 'past' AND m.exited_at IS NOT NULL))
ORDER BY m.joined_at DESC, m.id DESC
LIMIT $5 OFFSET $6
