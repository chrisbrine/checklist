-- Single-statement core health read for one ticket (CL-921 / CL-864 T8).
-- Reuses the exact `health_state::Ticket` columns and active target resolution from `operations/health.rs`.
-- $1 project_id, $2 task_id, $3 can_read_agents.
WITH RECURSIVE tree AS (
    SELECT a.*
    FROM checklist.tickets t
    JOIN checklist.attempts a
      ON a.project_id = t.project_id AND a.task_id = t.id AND a.id = t.active_attempt_id
    WHERE t.project_id = $1 AND t.id = $2 AND a.state = 'active'
    UNION
    SELECT a.*
    FROM tree p
    JOIN checklist.attempts a
      ON a.project_id = p.project_id AND a.task_id = p.task_id AND a.parent_attempt_id = p.id
    WHERE a.state = 'active'
),
attempt_target AS (
    SELECT 'attempt'::text AS kind,
           a.id::text AS id,
           a.phase,
           a.session_id::text AS session_id,
           a.authorization_generation::bigint AS generation,
           s.state AS session_state,
           CASE WHEN s.last_seen IS NOT NULL
                THEN to_char(s.last_seen AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS last_seen,
           floor(extract(epoch FROM p.health_progress_at))::bigint AS progress_at,
           p.id::text || ':' || COALESCE(md5(p.details->>'progress'), 'started') AS progress_id,
           CASE WHEN $3 THEN NULLIF(COALESCE(
               NULLIF(a.details->>'actor_display', ''),
               NULLIF(s.details->>'label', '')
           ), '') END AS label,
           NULLIF(a.details->>'waiting_for_resource', '') AS attempt_waiting,
           NULLIF(a.details->>'last_checkpoint', '') AS attempt_checkpoint_at,
           0 AS priority
    FROM tree a
    JOIN checklist.sessions s
      ON s.id = a.session_id AND s.authorization_generation = a.authorization_generation
      AND s.ended_at IS NULL
    JOIN checklist.issuer_bindings i
      ON i.id = s.id AND i.generation = s.authorization_generation AND i.revoked_at IS NULL
    JOIN checklist.project_grants g
      ON g.issuer_id = s.id AND g.project_id = a.project_id AND g.revoked_at IS NULL
    LEFT JOIN LATERAL (
        SELECT p.* FROM tree p
        WHERE p.health_progress_at IS NOT NULL
        ORDER BY p.health_progress_at DESC, p.id
        LIMIT 1
    ) p ON true
    WHERE a.parent_attempt_id IS NULL
),
triage_target AS (
    SELECT 'orchestration'::text AS kind,
           o.id::text AS id,
           'implementation'::text AS phase,
           o.session_id::text AS session_id,
           o.authorization_generation::bigint AS generation,
           s.state AS session_state,
           CASE WHEN s.last_seen IS NOT NULL
                THEN to_char(s.last_seen AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS last_seen,
           floor(extract(epoch FROM COALESCE((o.details->>'last_checkpoint')::timestamptz, o.started_at)))::bigint AS progress_at,
           o.id::text || ':' || COALESCE(md5(o.details->>'progress'), 'started') AS progress_id,
           CASE WHEN $3 THEN NULLIF(s.details->>'label', '') END AS label,
           NULL::text AS attempt_waiting,
           NULL::text AS attempt_checkpoint_at,
           1 AS priority
    FROM checklist.triage_memberships m
    JOIN checklist.triage_orchestrations o
      ON o.project_id = m.project_id AND o.triage_id = m.triage_id
    JOIN checklist.sessions s
      ON s.id = o.session_id AND s.ended_at IS NULL
      AND s.authorization_generation = o.authorization_generation
    JOIN checklist.issuer_bindings i
      ON i.id = s.id AND i.generation = s.authorization_generation AND i.revoked_at IS NULL
    JOIN checklist.project_grants g
      ON g.issuer_id = s.id AND g.project_id = o.project_id AND g.revoked_at IS NULL
    WHERE m.project_id = $1 AND m.task_id = $2 AND m.exited_at IS NULL
      AND o.ended_at IS NULL AND o.state = 'active'
),
chosen_target AS (
    SELECT * FROM (SELECT * FROM attempt_target UNION ALL SELECT * FROM triage_target) targets
    ORDER BY priority
    LIMIT 1
)
SELECT t.revision::bigint AS revision,
       COALESCE(st.category, 'unknown') AS category,
       COALESCE(st.category, 'unknown') AS status_category,
       COALESCE((t.details->>'acceptance_revision')::bigint, 1) AS acceptance,
       t.current_manifest_id::text AS manifest,
       floor(extract(epoch FROM t.created_at))::bigint AS created,
       t.details->'work_health' AS health,
       p.details->'work_health_settings' AS settings,
       p.details->>'work_health_generation' AS settings_generation,
       floor(extract(epoch FROM (p.details->>'work_health_changed_at')::timestamptz))::bigint AS settings_changed_at,
       (p.archived OR t.archived) AS archived_scope,
       floor(extract(epoch FROM transaction_timestamp()))::bigint AS now_epoch,
       ct.kind AS target_kind,
       ct.id AS target_id,
       ct.phase AS target_phase,
       ct.session_id AS target_session_id,
       ct.generation AS target_generation,
       ct.session_state AS target_session_state,
       ct.last_seen AS target_last_seen,
       ct.progress_at AS target_progress_at,
       ct.progress_id AS target_progress_id,
       ct.label AS target_label,
       COALESCE(ct.attempt_waiting, aa.waiting_for_resource) AS attempt_waiting,
       COALESCE(ct.attempt_checkpoint_at, aa.last_checkpoint) AS attempt_checkpoint_at,
       cw.reason AS coord_wait_reason,
       cw.actor AS coord_wait_actor,
       cw.created_at AS coord_wait_at,
       cw.due_at AS coord_wait_due_at,
       COALESCE((
           SELECT count(*)::bigint
           FROM checklist.workflow_records w
           WHERE w.project_id = t.project_id AND w.family = 'source_execution'
             AND w.task_id = t.id
             AND (w.state IN ('queued', 'running', 'interrupted')
                  OR w.details->'process_stop_unverified' = 'true'::jsonb)
       ), 0) AS running_sources
FROM checklist.tickets t
JOIN checklist.projects p ON p.id = t.project_id
LEFT JOIN checklist.statuses st ON (st.project_id, st.id) = (t.project_id, t.status_id)
LEFT JOIN chosen_target ct ON true
LEFT JOIN LATERAL (
    SELECT NULLIF(a.details->>'waiting_for_resource', '') AS waiting_for_resource,
           NULLIF(a.details->>'last_checkpoint', '') AS last_checkpoint
    FROM checklist.attempts a
    WHERE t.active_attempt_id IS NOT NULL
      AND a.project_id = t.project_id AND a.id = t.active_attempt_id
      AND a.state = 'active'
    LIMIT 1
) aa ON true
LEFT JOIN LATERAL (
    SELECT COALESCE(NULLIF(w.details->>'reason', ''), NULLIF(w.details->>'summary', ''), 'Waiting on coordination') AS reason,
           CASE WHEN $3 THEN NULLIF(COALESCE(
               NULLIF(w.details->>'actor_display', ''),
               CASE WHEN w.actor IN ('owner', 'human') THEN 'Owner'
                    WHEN w.actor = 'system' THEN 'Checklist'
                    ELSE COALESCE((
                        SELECT NULLIF(i.display_label, '')
                        FROM checklist.issuer_bindings i
                        WHERE i.principal = w.actor
                        ORDER BY i.created_at DESC, i.id LIMIT 1
                    ), NULLIF(w.actor, '')) END
           ), '') END AS actor,
           CASE WHEN w.created_at IS NOT NULL
                THEN to_char(w.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS created_at,
           NULLIF(w.details->>'due_at', '') AS due_at
    FROM checklist.workflow_records w
    WHERE w.project_id = t.project_id AND w.family = 'coordination_wait'
      AND w.task_id = t.id AND w.state = 'active'
    ORDER BY w.created_at DESC NULLS LAST, w.id DESC
    LIMIT 1
) cw ON true
WHERE t.project_id = $1 AND t.id = $2 AND NOT t.trashed AND NOT t.purged
