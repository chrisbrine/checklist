-- Shared prefix for MediaItems and MediaItemCounts: round, schema check, manifest members, listed items, and base filters ($1..=$10).
WITH round_ctx AS MATERIALIZED (
    SELECT r.id, r.project_id, r.state, r.details->>'type_revision_id' AS type_revision_id,
           COALESCE(checklist.retention_receipt_payload(r.payload_id), r.details::jsonb) AS round_body,
           COALESCE(checklist.retention_receipt_payload(d.payload_id), d.details::jsonb) AS def_body
    FROM checklist.media_records r
    JOIN checklist.media_records d
      ON (d.project_id, d.id, d.family) =
         (r.project_id, r.details->>'type_revision_id', 'media_review_type_revision')
    WHERE r.project_id = $1 AND r.id = $2 AND r.family = 'media_round'
      AND r.state IN ('draft', 'open', 'closed', 'canceled', 'archived')
), meta_base AS MATERIALIZED (
    SELECT jsonb_path_query_array(round_body, '$.dismissed_suggestions.*.target_id') AS dismissed,
           def_body->'schema' AS schema,
           left(COALESCE(round_body->>'title', ''), 512) AS round_title
    FROM round_ctx
), schema_check AS (
    SELECT NOT EXISTS (
        SELECT 1 FROM unnest($3::text[]) req(fid)
        WHERE NOT EXISTS (
            SELECT 1 FROM meta_base mb, jsonb_array_elements(mb.schema->'fields') f
            WHERE f->>'id' = req.fid
        )
    ) AND NOT EXISTS (
        SELECT 1 FROM unnest($4::text[]) req(fid)
        WHERE NOT EXISTS (
            SELECT 1 FROM meta_base mb, jsonb_array_elements(mb.schema->'fields') f
            WHERE f->>'id' = req.fid AND f->>'kind' = 'choice'
        )
    ) AS valid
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
    UNION ALL
    SELECT entry.item_id, entry.target_id, entry.review_basis_signature
    FROM manifest_root m
    CROSS JOIN LATERAL (SELECT checklist.retention_receipt_payload(m.payload_id) AS body) det
    CROSS JOIN LATERAL jsonb_to_recordset(
        CASE WHEN m.payload_id IS NOT NULL AND NOT (m.details ? 'page_count')
                  AND jsonb_typeof(det.body->'items') = 'array'
             THEN det.body->'items' END
    ) AS entry(item_id text, target_id text, review_basis_signature text)
    UNION ALL
    SELECT entry.item_id, entry.target_id, entry.review_basis_signature
    FROM manifest_root m
    JOIN checklist.media_records page
      ON page.project_id = $1 AND page.round_id = $2
     AND page.family = 'media_round_manifest_page' AND page.details->>'manifest_id' = m.id
    CROSS JOIN LATERAL jsonb_to_recordset(page.details->'items')
        AS entry(item_id text, target_id text, review_basis_signature text)
), listed AS MATERIALIZED (
    SELECT i.id::text AS id, i.revision::text AS revision, t.id::text AS target_id,
           (m.item_id IS NOT NULL) AS published,
           COALESCE(t.details->'publication_ready' = 'true'::jsonb, false) AS ready,
           COALESCE(t.details->'metadata', '{}'::jsonb) AS metadata,
           left(COALESCE(NULLIF(t.details->>'title', ''), NULLIF(i.details->>'title', ''), 'Media item'), 512) AS title,
           COALESCE((i.details->>'order')::bigint, 0) AS item_order,
           CASE
               WHEN d.details->>'disposition' = 'withdrawn' THEN 'pending'
               WHEN m.item_id IS NULL THEN 'pending'
               WHEN d.id IS NULL AND i.details ? 'stale_predecessor_decision_id' THEN 'stale'
               WHEN d.id IS NULL THEN 'pending'
               WHEN d.details->>'review_basis_signature' IS DISTINCT FROM m.review_basis_signature THEN 'stale'
               ELSE COALESCE(d.details->>'disposition', 'pending')
           END AS disposition,
           i.task_id AS item_task_id,
           d.id::text AS decision_id,
           d.details->>'disposition' AS decision_disposition,
           COALESCE(
               COALESCE(checklist.retention_receipt_payload(d.payload_id), d.details::jsonb)->>'note',
               ''
           ) AS decision_note,
           t.details->>'review_basis_signature' AS basis,
           COALESCE(t.details->>'published_from_target_id', '') AS lineage
    FROM round_ctx r
    JOIN checklist.media_records i
      ON i.project_id = r.project_id AND i.family = 'media_item' AND i.round_id = r.id
     AND COALESCE(i.state, '') NOT IN ('deleted', 'deleting', 'tombstone')
    LEFT JOIN member m ON m.item_id = i.id
    JOIN checklist.media_records t
      ON (t.project_id, t.id, t.family) =
         (i.project_id, COALESCE(m.target_id, i.details->>'draft_target_id'), 'media_item_target')
     AND t.item_id = i.id
    LEFT JOIN checklist.media_records d
      ON (d.project_id, d.id, d.family) =
         (i.project_id, i.details->>'last_decision_id', 'media_owner_decision')
     AND d.item_id = i.id
), same_target AS MATERIALIZED (
    SELECT l.metadata FROM listed l WHERE $5::text IS NOT NULL AND l.id = $5
), matched_items AS MATERIALIZED (
    SELECT l.*
    FROM listed l
    CROSS JOIN meta_base mb
    WHERE ($5::text IS NULL OR (
              EXISTS (SELECT 1 FROM same_target)
              AND NOT EXISTS (
                  SELECT 1 FROM same_target st, unnest($6::text[]) f(fid)
                  WHERE l.metadata->f.fid IS DISTINCT FROM st.metadata->f.fid
              )
          ))
      AND ($7::text IS NULL
           OR ($7 = 'has' AND EXISTS (
               SELECT 1 FROM (
                   SELECT s.details FROM checklist.media_records s
                   WHERE s.project_id = $1 AND s.family = 'media_suggestion'
                     AND s.round_id = $2 AND s.item_id = l.id
                   ORDER BY s.storage_order DESC LIMIT 100
               ) s
               WHERE s.details->>'review_basis_signature' = l.basis
                 AND (s.details->>'target_id' = l.target_id
                      OR (s.details->>'target_phase' = 'draft' AND s.details->>'target_id' = l.lineage))
                 AND (s.details->>'disposition' NOT IN ('changes_requested', 'needs_look')
                      OR NOT mb.dismissed ?| ARRAY[l.target_id, l.lineage])
           ))
           OR ($7 = 'none' AND NOT EXISTS (
               SELECT 1 FROM (
                   SELECT s.details FROM checklist.media_records s
                   WHERE s.project_id = $1 AND s.family = 'media_suggestion'
                     AND s.round_id = $2 AND s.item_id = l.id
                   ORDER BY s.storage_order DESC LIMIT 100
               ) s
               WHERE s.details->>'review_basis_signature' = l.basis
                 AND (s.details->>'target_id' = l.target_id
                      OR (s.details->>'target_phase' = 'draft' AND s.details->>'target_id' = l.lineage))
                 AND (s.details->>'disposition' NOT IN ('changes_requested', 'needs_look')
                      OR NOT mb.dismissed ?| ARRAY[l.target_id, l.lineage])
           ))
           OR ($7 = 'no_changes_requested' AND NOT EXISTS (
               SELECT 1 FROM (
                   SELECT s.details FROM checklist.media_records s
                   WHERE s.project_id = $1 AND s.family = 'media_suggestion'
                     AND s.round_id = $2 AND s.item_id = l.id
                   ORDER BY s.storage_order DESC LIMIT 100
               ) s
               WHERE s.details->>'review_basis_signature' = l.basis
                 AND (s.details->>'target_id' = l.target_id
                      OR (s.details->>'target_phase' = 'draft' AND s.details->>'target_id' = l.lineage))
                 AND s.details->>'disposition' = 'changes_requested'
                 AND NOT mb.dismissed ?| ARRAY[l.target_id, l.lineage]
           )))
      AND (NOT $8 OR (
              (l.decision_disposition IS DISTINCT FROM 'withdrawn' AND l.decision_note <> '')
              OR l.id = ANY($9::text[])
              OR EXISTS (
                  SELECT 1 FROM (
                      SELECT s.details, s.payload_id FROM checklist.media_records s
                      WHERE s.project_id = $1 AND s.family = 'media_suggestion'
                        AND s.round_id = $2 AND s.item_id = l.id
                      ORDER BY s.storage_order DESC LIMIT 100
                  ) s
                  WHERE s.details->>'review_basis_signature' = l.basis
                    AND (s.details->>'target_id' = l.target_id
                         OR (s.details->>'target_phase' = 'draft' AND s.details->>'target_id' = l.lineage))
                    AND (s.details->>'disposition' NOT IN ('changes_requested', 'needs_look')
                         OR NOT mb.dismissed ?| ARRAY[l.target_id, l.lineage])
                    AND COALESCE(
                        COALESCE(checklist.retention_receipt_payload(s.payload_id), s.details::jsonb)->>'note',
                        ''
                    ) <> ''
              )
          ))
)
