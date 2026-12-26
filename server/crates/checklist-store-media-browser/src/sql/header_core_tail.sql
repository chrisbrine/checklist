, open_waiting AS (
    SELECT count(*)::bigint AS waiting
    FROM round_items i
    JOIN members mem ON mem.item_id = i.id
    LEFT JOIN pending_hr hr ON hr.item_id = i.id
    LEFT JOIN checklist.media_records d
      ON (d.project_id, d.id, d.family) = ($1, i.details->>'last_decision_id', 'media_owner_decision')
     AND d.item_id = i.id
    WHERE hr.item_id IS NULL
      AND (d.id IS NULL OR d.details->>'disposition' = 'withdrawn'
           OR d.details->>'review_basis_signature' IS DISTINCT FROM mem.review_basis_signature)
), draft_eval AS (
    SELECT i.id AS item_id,
           (t.details->'publication_ready' IS NULL
            OR t.details->>'type_revision_id' IS DISTINCT FROM def.id) AS needs_check
    FROM round_row r
    CROSS JOIN typ_row typ
    CROSS JOIN def_row def
    JOIN round_items i ON true
    LEFT JOIN pending_hr hr ON hr.item_id = i.id
    JOIN checklist.media_records t
      ON (t.project_id, t.id, t.family) = ($1, i.details->>'draft_target_id', 'media_item_target')
     AND t.item_id = i.id
    WHERE r.state = 'draft' AND typ.type_adopted
      AND COALESCE(def.body->'schema'->'layout'->'review_in_draft' = 'true'::jsonb, false)
      AND hr.item_id IS NULL
      AND (t.details->'publication_ready' IS DISTINCT FROM 'false'::jsonb
           OR t.details->>'type_revision_id' IS DISTINCT FROM def.id)
)
SELECT r.id::text AS id,
       r.project_id::text AS project_id,
       r.revision::text AS revision,
       r.type_id::text AS type_id,
       typ.type_title,
       typ.type_retired,
       left(COALESCE(r.body->>'title', ''), 512) AS title,
       r.state AS state,
       (SELECT count(*)::bigint FROM round_items) AS item_count,
       CASE r.state
           WHEN 'open' THEN (SELECT waiting FROM open_waiting)
           WHEN 'draft' THEN (SELECT count(*) FILTER (WHERE NOT needs_check)::bigint FROM draft_eval)
           ELSE 0::bigint
       END AS waiting_count,
       t.id::text AS task_id,
       t.key::text AS task_key,
       t.title AS task_title,
       s.name AS task_status_name,
       COALESCE(
           r.body->>'created_at',
           to_char(r.authored_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
       ) AS created_at,
       COALESCE(r.task_id, r.body->>'task_id')::text AS round_task_id,
       r.body AS round_body,
       def.body AS def_body,
       ctx.body AS ctx_body,
       COALESCE(
           (SELECT jsonb_agg(item_id) FROM draft_eval WHERE needs_check),
           '[]'::jsonb
       ) AS check_draft_items
FROM round_row r
CROSS JOIN typ_row typ
CROSS JOIN def_row def
CROSS JOIN ctx_row ctx
LEFT JOIN checklist.tickets t
  ON $3 AND (t.project_id, t.id) = (r.project_id, COALESCE(r.task_id, r.body->>'task_id'))
 AND NOT t.trashed AND NOT t.purged
LEFT JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
