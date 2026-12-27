JOIN checklist.projects p ON p.id = t.project_id
JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
LEFT JOIN checklist.triage_memberships m
  ON (m.project_id, m.task_id) = (t.project_id, t.id) AND m.exited_at IS NULL
LEFT JOIN checklist.attempts a
  ON (a.project_id, a.task_id, a.id) = (t.project_id, t.id, t.active_attempt_id) AND a.state = 'active'
LEFT JOIN checklist.sessions plan ON plan.id = t.assigned_session_id
LEFT JOIN checklist.sessions worker ON worker.id = a.session_id
CROSS JOIN LATERAL (SELECT
  nullif(btrim(regexp_replace(a.details->>'waiting_for_resource', '\s+', ' ', 'g')), '') AS wait,
  nullif(btrim(regexp_replace(a.details->>'progress', '\s+', ' ', 'g')), '') AS progress,
  COALESCE(
    a.health_progress_at,
    CASE WHEN pg_input_is_valid(a.details->>'last_checkpoint', 'timestamptz')
         THEN (a.details->>'last_checkpoint')::timestamptz END,
    a.started_at
  ) AS last_sign_at
) live
CROSS JOIN LATERAL (SELECT
  nullif(btrim(CASE
    WHEN jsonb_typeof(t.details->'status_reason') = 'object' THEN t.details->'status_reason'->>'text'
    WHEN jsonb_typeof(t.details->'status_reason') = 'string' THEN t.details->>'status_reason'
  END), '') AS text
) legacy_sr
LEFT JOIN LATERAL (
  SELECT nullif(btrim(ev.payload->>'reason'), '') AS text
  FROM (
    SELECT e.kind, e.payload
    FROM checklist.events e
    WHERE e.project_id = t.project_id
      AND e.entity_id = t.id
      AND e.occurred_at >= COALESCE(t.created_at, '-infinity'::timestamptz)
      AND e.kind IN (
        'task_transitioned', 'status_changed', 'status_remapped', 'work_claimed',
        'work_released', 'work_submitted', 'claim_revoked', 'work_released_native_closure',
        'review_requested', 'review_reject', 'human_approval_reject', 'task_completed')
    ORDER BY e.seq DESC
    LIMIT 1
  ) ev
  WHERE CASE
    WHEN ev.payload ? 'to_status_id' THEN ev.payload->>'to_status_id' = t.status_id
    WHEN ev.kind = 'work_released' THEN s.category IN ('queued', 'review')
    ELSE true END
) sr ON true
LEFT JOIN LATERAL (
  SELECT jsonb_agg(jsonb_build_object('id', g.id, 'name', g.name, 'color', g.color)
           ORDER BY g.sort_order, g.id) AS list
  FROM checklist.ticket_tags link
  JOIN checklist.tags g ON (g.project_id, g.id) = (link.project_id, link.tag_id)
  WHERE link.project_id = t.project_id AND link.ticket_id = t.id
) tags ON true
LEFT JOIN LATERAL (
  WITH req AS (
    SELECT pt.id AS pt_id, pt.key AS pt_key, pt.title AS pt_title,
           COALESCE(ps.name, 'Unknown') AS ps_name,
           checklist.ticket_counter_category(pt.readiness, ps.category) AS ps_cat,
           (r.state <> 'unresolved' AND pt.id IS NOT NULL AND NOT pt.purged AND NOT pt.trashed) AS visible,
           (r.state <> 'unresolved' AND pt.id IS NOT NULL AND NOT pt.purged AND NOT pt.trashed
            AND COALESCE(pt.details->>'disposition', 'open') <> 'superseded'
            AND ps.category IN ('done', 'completed')) AS satisfied
    FROM checklist.relations r
    LEFT JOIN checklist.tickets pt
      ON (pt.project_id, pt.id) = (r.project_id, r.target_task_id) AND r.state <> 'unresolved'
    LEFT JOIN checklist.statuses ps ON (ps.project_id, ps.id) = (pt.project_id, pt.status_id)
    WHERE r.project_id = t.project_id
      AND r.source_task_id = t.id
      AND r.relation = 'depends_on'
      AND COALESCE(r.required, true)
      AND r.state <> 'removed'
  ), vis_ids AS (
    SELECT pt_id, pt_key
    FROM (
      SELECT DISTINCT ON (pt_id) pt_id, pt_key
      FROM req
      WHERE visible
      ORDER BY pt_id
    ) uniq
    ORDER BY pt_key COLLATE checklist.ticket_label_order, pt_id
    LIMIT 20
  )
  SELECT
    count(*) FILTER (WHERE NOT satisfied) AS waits_count,
    (count(DISTINCT pt_id) FILTER (WHERE visible) > 20 OR COALESCE(bool_or(NOT visible), false)) AS waits_more,
    COALESCE((SELECT jsonb_agg(pt_id ORDER BY pt_key COLLATE checklist.ticket_label_order, pt_id) FROM vis_ids), '[]'::jsonb) AS waits_ids,
    (SELECT jsonb_build_object(
       'id', r.pt_id, 'project_id', t.project_id, 'key', r.pt_key,
       'title', r.pt_title, 'status_name', r.ps_name, 'status_category', r.ps_cat)
     FROM req r
     WHERE r.visible AND NOT r.satisfied
     ORDER BY r.pt_key COLLATE checklist.ticket_label_order, r.pt_id
     LIMIT 1) AS waits_for
  FROM req
) prereqs ON NOT t.trashed
