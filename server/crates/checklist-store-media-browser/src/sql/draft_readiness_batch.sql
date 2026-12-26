-- Batched retained Draft readiness lookup (items + targets + definitions + all candidates in 1 query).
WITH req AS MATERIALIZED (
    SELECT DISTINCT round_id, item_id
    FROM unnest($2::text[], $3::text[]) AS r(round_id, item_id)
), loaded AS MATERIALIZED (
    SELECT r.id AS round_id,
           i.id AS item_id,
           COALESCE(checklist.retention_receipt_payload(def.payload_id), def.details::jsonb)
               || jsonb_strip_nulls(jsonb_build_object(
                   'id', def.id, 'type_id', def.type_id, 'revision', def.revision
               )) AS def_body,
           COALESCE(checklist.retention_receipt_payload(i.payload_id), i.details::jsonb)
               || jsonb_strip_nulls(jsonb_build_object(
                   'id', i.id, 'round_id', i.round_id, 'revision', i.revision
               )) AS item_body,
           COALESCE(checklist.retention_receipt_payload(t.payload_id), t.details::jsonb)
               || jsonb_strip_nulls(jsonb_build_object(
                   'id', t.id, 'round_id', t.round_id, 'item_id', t.item_id, 'revision', t.revision
               )) AS target_body
    FROM req
    JOIN checklist.media_records r
      ON (r.project_id, r.id, r.family) = ($1, req.round_id, 'media_round')
    JOIN checklist.media_records def
      ON (def.project_id, def.id, def.family) =
         ($1, r.details->>'type_revision_id', 'media_review_type_revision')
    JOIN checklist.media_records i
      ON (i.project_id, i.id, i.family) = ($1, req.item_id, 'media_item')
     AND i.round_id = r.id
    JOIN checklist.media_records t
      ON (t.project_id, t.id, t.family) =
         ($1, i.details->>'draft_target_id', 'media_item_target')
     AND t.item_id = i.id
), cand_ids AS MATERIALIZED (
    SELECT DISTINCT cid
    FROM loaded
    CROSS JOIN LATERAL jsonb_array_elements_text(
        CASE WHEN jsonb_typeof(target_body->'candidate_ids') = 'array'
             THEN target_body->'candidate_ids' ELSE '[]'::jsonb END
    ) AS cid
)
SELECT 'item'::text AS kind,
       round_id::text AS round_id,
       item_id::text AS item_id,
       item_body AS body,
       target_body AS target_body,
       def_body AS def_body
FROM loaded
UNION ALL
SELECT 'candidate'::text AS kind,
       ''::text AS round_id,
       c.id::text AS item_id,
       COALESCE(checklist.retention_receipt_payload(c.payload_id), c.details::jsonb)
           || jsonb_strip_nulls(jsonb_build_object(
               'id', c.id, 'round_id', c.round_id, 'item_id', c.item_id, 'revision', c.revision
           )) AS body,
       NULL::jsonb AS target_body,
       NULL::jsonb AS def_body
FROM cand_ids
JOIN checklist.media_records c
  ON (c.project_id, c.id, c.family) = ($1, cand_ids.cid, 'media_candidate')
