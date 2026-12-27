, active_tickets AS (
    SELECT t.project_id, t.id, t.key, left(t.title, 256) AS title, t.active_attempt_id,
           COALESCE(
               NULLIF(left(regexp_replace(st.name, E'[\\x00-\\x1F\\x7F]', '', 'g'), 64), ''),
               st.category
           ) AS state
    FROM checklist.tickets t
    JOIN checklist.statuses st ON st.project_id = t.project_id AND st.id = t.status_id
    WHERE t.active_attempt_id IS NOT NULL
      AND t.project_id = ANY($2::text[])
      AND t.project_id IN (SELECT project_id FROM live_sessions WHERE is_live)
      AND NOT (t.archived OR t.trashed OR t.purged)
      AND st.category NOT IN ('done', 'completed', 'canceled', 'cancelled')
), current_claims AS (
    SELECT a.project_id, a.id, a.task_id, a.session_id, a.principal,
           a.authorization_generation, a.phase, a.started_at
    FROM active_tickets t
    JOIN checklist.attempts a
      ON (a.project_id, a.task_id, a.id) = (t.project_id, t.id, t.active_attempt_id)
    JOIN checklist.installation i
      ON (i.incarnation, i.authority_epoch) = (a.authority_incarnation, a.authority_epoch)
    WHERE a.state = 'active' AND a.ended_at IS NULL
      AND a.phase IN ('implementation', 'review') AND a.parent_attempt_id IS NULL
    UNION ALL
    SELECT a.project_id, a.id, a.task_id, a.session_id, a.principal,
           a.authorization_generation, a.phase, a.started_at
    FROM current_claims parent
    JOIN checklist.attempts a
      ON (a.project_id, a.task_id, a.parent_attempt_id) = (parent.project_id, parent.task_id, parent.id)
    JOIN checklist.installation i
      ON (i.incarnation, i.authority_epoch) = (a.authority_incarnation, a.authority_epoch)
    WHERE a.state = 'active' AND a.ended_at IS NULL
      AND a.phase IN ('implementation', 'review')
), ticket_work AS (
    SELECT DISTINCT ON (s.project_id, s.session_id, t.id)
           s.project_id, s.session_id, 'ticket'::text AS kind,
           t.id, t.key, t.title, t.state,
           CASE a.phase WHEN 'implementation' THEN 'implementer' ELSE 'reviewer' END AS role,
           a.started_at AS since
    FROM live_sessions s
    JOIN current_claims a
      ON a.project_id = s.project_id AND a.session_id = s.session_id
     AND a.principal = s.principal
     AND a.authorization_generation = s.authorization_generation
    JOIN active_tickets t ON t.project_id = a.project_id AND t.id = a.task_id
    WHERE s.is_live
    ORDER BY s.project_id, s.session_id, t.id, a.started_at DESC NULLS LAST, a.id
), all_work AS (
    SELECT * FROM ticket_work
    UNION ALL
    SELECT s.project_id, s.session_id, 'triage'::text AS kind,
           t.id, t.key, left(t.name, 256) AS title, 'orchestrating'::text AS state,
           'orchestrator'::text AS role, o.started_at AS since
    FROM live_sessions s
    JOIN checklist.triage_orchestrations o
      ON o.project_id = s.project_id AND o.session_id = s.session_id
     AND o.authorization_generation = s.authorization_generation
    JOIN checklist.triages t ON t.project_id = o.project_id AND t.id = o.triage_id
    WHERE s.is_live
      AND s.project_id = ANY($2::text[])
      AND o.ended_at IS NULL AND o.state = 'active' AND NOT t.archived
      AND COALESCE(o.details->'binding_generation', to_jsonb(o.authorization_generation))
          = to_jsonb(o.authorization_generation)
), ranked_work AS (
    SELECT project_id, session_id, kind, id, key, title, state, role, since,
           row_number() OVER (
               PARTITION BY project_id, session_id
               ORDER BY since DESC NULLS LAST, kind, id
           ) AS rn
    FROM all_work
), work_arrays AS (
    SELECT project_id, session_id,
           jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
               'kind', kind,
               'project_id', project_id,
               'id', id,
               'key', key,
               'title', title,
               'state', state,
               'role', role,
               'since', to_char(since AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
           )) ORDER BY rn) AS items
    FROM ranked_work
    WHERE rn <= 50
    GROUP BY project_id, session_id
), agent_rows AS (
    SELECT s.*,
           CASE WHEN s.is_live AND s.project_id = ANY($2::text[])
                THEN COALESCE(w.items, '[]'::jsonb) END AS work,
           (s.is_live AND (
               w.items IS NOT NULL
               OR COALESCE(
                   s.verified_seen BETWEEN statement_timestamp() - interval '2 hours'
                                       AND statement_timestamp(),
                   false
               )
           )) AS is_active
    FROM live_sessions s
    LEFT JOIN work_arrays w
      ON w.project_id = s.project_id AND w.session_id = s.session_id
)
