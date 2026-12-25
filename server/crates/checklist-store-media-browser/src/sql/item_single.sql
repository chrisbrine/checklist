-- Statement 1 of MediaItemRead: single item, round, definition, target, decision, ticket, candidates.
WITH round_ctx AS MATERIALIZED (
    SELECT r.id, r.project_id, r.state,
           COALESCE(checklist.retention_receipt_payload(r.payload_id), r.details::jsonb) AS round_body,
           COALESCE(checklist.retention_receipt_payload(d.payload_id), d.details::jsonb) AS def_body
    FROM checklist.media_records r
    JOIN checklist.media_records d
      ON (d.project_id, d.id, d.family) =
         (r.project_id, r.details->>'type_revision_id', 'media_review_type_revision')
    WHERE r.project_id = $1 AND r.id = $2 AND r.family = 'media_round'
      AND r.state IN ('draft', 'open', 'closed', 'canceled', 'archived')
), manifest_root AS MATERIALIZED (
    SELECT m.id, m.payload_id, m.details
    FROM round_ctx r
    JOIN checklist.media_records m
      ON (m.project_id, m.id, m.family) =
         (r.project_id, r.round_body->>'manifest_id', 'media_round_manifest')
    WHERE m.round_id = r.id
), member AS MATERIALIZED (
    SELECT entry.item_id, entry.target_id, entry.review_basis_signature
    FROM manifest_root m
    CROSS JOIN LATERAL jsonb_to_recordset(
        CASE WHEN jsonb_typeof(m.details->'items') = 'array' THEN m.details->'items' END
    ) AS entry(item_id text, target_id text, review_basis_signature text)
    WHERE entry.item_id = $3
    UNION ALL
    SELECT entry.item_id, entry.target_id, entry.review_basis_signature
    FROM manifest_root m
    CROSS JOIN LATERAL (SELECT checklist.retention_receipt_payload(m.payload_id) AS body) det
    CROSS JOIN LATERAL jsonb_to_recordset(
        CASE WHEN m.payload_id IS NOT NULL AND NOT (m.details ? 'page_count')
                  AND jsonb_typeof(det.body->'items') = 'array'
             THEN det.body->'items' END
    ) AS entry(item_id text, target_id text, review_basis_signature text)
    WHERE entry.item_id = $3
    UNION ALL
    SELECT entry.item_id, entry.target_id, entry.review_basis_signature
    FROM manifest_root m
    JOIN checklist.media_records page
      ON page.project_id = $1 AND page.round_id = $2
     AND page.family = 'media_round_manifest_page' AND page.details->>'manifest_id' = m.id
    CROSS JOIN LATERAL jsonb_to_recordset(page.details->'items')
        AS entry(item_id text, target_id text, review_basis_signature text)
    WHERE entry.item_id = $3
)
SELECT i.id::text AS id,
       i.project_id::text AS project_id,
       i.round_id::text AS round_id,
       i.revision::text AS revision,
       t.id::text AS target_id,
       (m.item_id IS NOT NULL) AS published,
       COALESCE(tb.body->'publication_ready' = 'true'::jsonb, false) AS ready,
       left(COALESCE(NULLIF(tb.body->>'title', ''), NULLIF(i.details->>'title', ''), 'Media item'), 512) AS title,
       COALESCE((i.details->>'order')::bigint, 0) AS item_order,
       CASE
           WHEN d.details->>'disposition' = 'withdrawn' THEN 'pending'
           WHEN m.item_id IS NULL THEN 'pending'
           WHEN d.id IS NULL AND i.details ? 'stale_predecessor_decision_id' THEN 'stale'
           WHEN d.id IS NULL THEN 'pending'
           WHEN d.details->>'review_basis_signature' IS DISTINCT FROM m.review_basis_signature THEN 'stale'
           ELSE COALESCE(d.details->>'disposition', 'pending')
       END AS disposition,
       left(COALESCE(r.round_body->>'title', ''), 512) AS round_title,
       r.def_body->'schema' AS schema,
       jsonb_path_query_array(r.round_body, '$.dismissed_suggestions.*.target_id') AS dismissed,
       tb.body AS target_body,
       COALESCE(cands.list, '[]'::jsonb) AS candidates_json,
       d.id::text AS decision_id,
       CASE WHEN d.id IS NOT NULL THEN
           COALESCE(checklist.retention_receipt_payload(d.payload_id), d.details::jsonb)
       END AS decision_body,
       CASE WHEN d.id IS NOT NULL THEN
           COALESCE(
               d.details->>'created_at',
               to_char(d.authored_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
           )
       END AS decision_created_at,
       tk.id::text AS task_id,
       tk.key::text AS task_key,
       tk.title AS task_title,
       st.name AS task_status_name
FROM round_ctx r
JOIN checklist.media_records i
  ON (i.project_id, i.id, i.family) = (r.project_id, $3, 'media_item')
 AND i.round_id = r.id
 AND COALESCE(i.state, '') NOT IN ('deleted', 'deleting', 'tombstone')
LEFT JOIN member m ON m.item_id = i.id
JOIN checklist.media_records t
  ON (t.project_id, t.id, t.family) =
     (i.project_id, COALESCE(m.target_id, i.details->>'draft_target_id'), 'media_item_target')
 AND t.item_id = i.id
CROSS JOIN LATERAL (
    SELECT COALESCE(checklist.retention_receipt_payload(t.payload_id), t.details::jsonb) AS body
) tb
LEFT JOIN checklist.media_records d
  ON (d.project_id, d.id, d.family) =
     (i.project_id, i.details->>'last_decision_id', 'media_owner_decision')
 AND d.item_id = i.id
LEFT JOIN checklist.tickets tk
  ON $4 AND (tk.project_id, tk.id) = (i.project_id, i.task_id)
 AND NOT tk.trashed AND NOT tk.purged
LEFT JOIN checklist.statuses st ON (st.project_id, st.id) = (tk.project_id, tk.status_id)
LEFT JOIN LATERAL (
    SELECT jsonb_agg(
        jsonb_build_object(
            'id', c_rec.id,
            'body', COALESCE(checklist.retention_receipt_payload(c_rec.payload_id), c_rec.details::jsonb)
        ) ORDER BY c.place
    ) AS list
    FROM jsonb_path_query(tb.body, '$.candidate_ids[*]') WITH ORDINALITY AS c(id, place)
    JOIN checklist.media_records c_rec
      ON (c_rec.project_id, c_rec.id, c_rec.family) = ($1, c.id#>>'{}', 'media_candidate')
) cands ON true
