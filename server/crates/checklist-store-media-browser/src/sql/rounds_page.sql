-- Paged rounds for MediaRounds: 51 rounds first, then item/waiting counts for those only.
WITH page_rounds AS MATERIALIZED (
    SELECT r.id, r.project_id, r.revision, r.type_id, r.state, r.task_id, r.storage_order,
           r.authored_at, r.details
    FROM checklist.media_records r
    WHERE r.project_id = $1
      AND r.family = 'media_round'
      AND r.state = ANY($2::text[])
      AND ($3::text IS NULL OR r.type_id = $3)
    ORDER BY r.storage_order DESC, r.id COLLATE "C" DESC
    LIMIT $4 OFFSET $5
), pending_hr AS MATERIALIZED (
    SELECT DISTINCT COALESCE(h.details->>'media_item_id', h.form->>'media_item_id') AS item_id
    FROM checklist.human_requests h
    WHERE h.project_id = $1 AND h.state IN ('pending', 'open')
      AND COALESCE(h.details->>'media_item_id', h.form->>'media_item_id') IS NOT NULL
), round_defs AS MATERIALIZED (
    SELECT r.id AS round_id,
           typ.details->>'adopted_revision_id' IS NOT NULL AS type_adopted,
           COALESCE(typ.state = 'retired', false) AS type_retired,
           left(COALESCE(typ.details->>'title', ''), 512) AS type_title,
           def.id AS def_id,
           def.payload_id IS NOT NULL AS def_has_payload,
           COALESCE(
               COALESCE(checklist.retention_receipt_payload(def.payload_id), def.details::jsonb)
                   ->'schema'->'layout'->'review_in_draft' = 'true'::jsonb,
               false
           ) AS review_in_draft
    FROM page_rounds r
    JOIN checklist.media_records typ
      ON (typ.project_id, typ.id, typ.family) = (r.project_id, r.type_id, 'media_review_type')
    JOIN checklist.media_records def
      ON (def.project_id, def.id, def.family) =
         (r.project_id, r.details->>'type_revision_id', 'media_review_type_revision')
), round_items AS MATERIALIZED (
    SELECT i.round_id, i.id, i.details
    FROM page_rounds r
    JOIN checklist.media_records i
      ON i.project_id = r.project_id AND i.family = 'media_item' AND i.round_id = r.id
     AND COALESCE(i.state, '') NOT IN ('deleted', 'deleting', 'tombstone')
), manifests AS MATERIALIZED (
    SELECT m.project_id, m.round_id, m.id, m.payload_id, m.details
    FROM page_rounds r
    JOIN checklist.media_records m
      ON (m.project_id, m.id, m.family) =
         (r.project_id, r.details->>'manifest_id', 'media_round_manifest')
    WHERE r.state = 'open' AND m.round_id = r.id
), detached AS MATERIALIZED (
    SELECT id, project_id, round_id, checklist.retention_receipt_payload(payload_id) AS body
    FROM manifests WHERE payload_id IS NOT NULL AND NOT (details ? 'page_count')
), members AS MATERIALIZED (
    SELECT m.round_id, entry.item_id, entry.target_id, entry.review_basis_signature
    FROM manifests m
    CROSS JOIN LATERAL jsonb_to_recordset(
        CASE WHEN jsonb_typeof(m.details->'items') = 'array' THEN m.details->'items' END
    ) AS entry(item_id text, target_id text, review_basis_signature text)
    UNION ALL
    SELECT m.round_id, entry.item_id, entry.target_id, entry.review_basis_signature
    FROM detached m
    CROSS JOIN LATERAL jsonb_to_recordset(
        CASE WHEN jsonb_typeof(m.body->'items') = 'array' THEN m.body->'items' END
    ) AS entry(item_id text, target_id text, review_basis_signature text)
    UNION ALL
    SELECT m.round_id, entry.item_id, entry.target_id, entry.review_basis_signature
    FROM manifests m
    JOIN checklist.media_records page
      ON page.project_id = m.project_id AND page.round_id = m.round_id
     AND page.family = 'media_round_manifest_page' AND page.details->>'manifest_id' = m.id
    CROSS JOIN LATERAL jsonb_to_recordset(page.details->'items')
        AS entry(item_id text, target_id text, review_basis_signature text)
), item_totals AS (
    SELECT round_id, count(*)::bigint AS item_count
    FROM round_items GROUP BY round_id
), open_waiting AS (
    SELECT i.round_id, count(*)::bigint AS waiting
    FROM round_items i
    JOIN members mem ON mem.round_id = i.round_id AND mem.item_id = i.id
    LEFT JOIN pending_hr hr ON hr.item_id = i.id
    LEFT JOIN checklist.media_records d
      ON (d.project_id, d.id, d.family) = ($1, i.details->>'last_decision_id', 'media_owner_decision')
     AND d.item_id = i.id
    WHERE hr.item_id IS NULL
      AND (d.id IS NULL OR d.details->>'disposition' = 'withdrawn'
           OR d.details->>'review_basis_signature' IS DISTINCT FROM mem.review_basis_signature)
    GROUP BY i.round_id
), draft_eval AS (
    SELECT i.round_id, i.id AS item_id,
           (t.details->'publication_ready' IS NULL
            OR t.details->>'type_revision_id' IS DISTINCT FROM d.def_id) AS needs_check
    FROM page_rounds r
    JOIN round_defs d ON d.round_id = r.id AND d.type_adopted AND d.review_in_draft
    JOIN round_items i ON i.round_id = r.id
    LEFT JOIN pending_hr hr ON hr.item_id = i.id
    JOIN checklist.media_records t
      ON (t.project_id, t.id, t.family) = ($1, i.details->>'draft_target_id', 'media_item_target')
     AND t.item_id = i.id
    WHERE r.state = 'draft' AND hr.item_id IS NULL
      AND (t.details->'publication_ready' IS DISTINCT FROM 'false'::jsonb
           OR t.details->>'type_revision_id' IS DISTINCT FROM d.def_id)
), draft_waiting AS (
    SELECT round_id,
           count(*) FILTER (WHERE NOT needs_check)::bigint AS waiting,
           COALESCE(jsonb_agg(item_id) FILTER (WHERE needs_check), '[]'::jsonb) AS check_ids
    FROM draft_eval GROUP BY round_id
)
SELECT r.id::text AS id,
       r.project_id::text AS project_id,
       r.revision::text AS revision,
       r.type_id::text AS type_id,
       d.type_title,
       d.type_retired,
       left(COALESCE(r.details->>'title', ''), 512) AS title,
       r.state AS state,
       COALESCE(it.item_count, 0)::bigint AS item_count,
       CASE r.state
           WHEN 'open' THEN COALESCE(ow.waiting, 0)::bigint
           WHEN 'draft' THEN COALESCE(dw.waiting, 0)::bigint
           ELSE 0::bigint
       END AS waiting_count,
       t.id::text AS task_id,
       t.key::text AS task_key,
       t.title AS task_title,
       s.name AS task_status_name,
       COALESCE(
           r.details->>'created_at',
           to_char(r.authored_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
       ) AS created_at,
       COALESCE(dw.check_ids, '[]'::jsonb) AS check_draft_items
FROM page_rounds r
JOIN round_defs d ON d.round_id = r.id
LEFT JOIN item_totals it ON it.round_id = r.id
LEFT JOIN open_waiting ow ON ow.round_id = r.id
LEFT JOIN draft_waiting dw ON dw.round_id = r.id
LEFT JOIN checklist.tickets t
  ON $6 AND (t.project_id, t.id) = (r.project_id, r.task_id)
 AND NOT t.trashed AND NOT t.purged
LEFT JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
ORDER BY r.storage_order DESC, r.id COLLATE "C" DESC
