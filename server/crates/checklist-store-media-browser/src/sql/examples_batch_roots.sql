-- Statement 3 of MediaExamples: target, source round, item, decision, owner proof, both manifest roots.
SELECT req.ord::bigint AS ord,
       req.target_id,
       req.decision_id,
       (dec.id IS NOT NULL AND (
           dec.origin = 'owner_verified' AND dec.owner_proof_id IS NOT NULL
           OR dec.origin = 'human_ui'
       )) AS proved,
       COALESCE(checklist.retention_receipt_payload(t.payload_id), t.details::jsonb)
           || jsonb_strip_nulls(jsonb_build_object(
               'id', t.id, 'round_id', t.round_id, 'item_id', t.item_id, 'revision', t.revision
           )) AS target_body,
       COALESCE(checklist.retention_receipt_payload(src.payload_id), src.details::jsonb)
           || jsonb_strip_nulls(jsonb_build_object(
               'id', src.id, 'type_id', src.type_id, 'state', src.state, 'revision', src.revision
           )) AS source_body,
       COALESCE(checklist.retention_receipt_payload(it.payload_id), it.details::jsonb)
           || jsonb_strip_nulls(jsonb_build_object(
               'id', it.id, 'round_id', it.round_id, 'revision', it.revision
           )) AS item_body,
       COALESCE(checklist.retention_receipt_payload(dec.payload_id), dec.details::jsonb)
           || jsonb_strip_nulls(jsonb_build_object(
               'id', dec.id, 'round_id', dec.round_id, 'item_id', dec.item_id,
               'revision', dec.revision
           )) AS decision_body,
       COALESCE(
           dec.details->>'created_at',
           to_char(dec.authored_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
       ) AS decision_created_at,
       CASE WHEN dec_m.id IS NOT NULL THEN
           COALESCE(checklist.retention_receipt_payload(dec_m.payload_id), dec_m.details::jsonb)
               || jsonb_strip_nulls(jsonb_build_object('id', dec_m.id, 'round_id', dec_m.round_id))
       END AS dec_manifest_body,
       CASE WHEN cur_m.id IS NOT NULL THEN
           COALESCE(checklist.retention_receipt_payload(cur_m.payload_id), cur_m.details::jsonb)
               || jsonb_strip_nulls(jsonb_build_object('id', cur_m.id, 'round_id', cur_m.round_id))
       END AS cur_manifest_body,
       CASE WHEN def.id IS NOT NULL THEN
           COALESCE(checklist.retention_receipt_payload(def.payload_id), def.details::jsonb)->'schema'
       END AS schema
FROM unnest($2::text[], $3::text[]) WITH ORDINALITY AS req(target_id, decision_id, ord)
JOIN checklist.media_records t
  ON (t.project_id, t.id, t.family) = ($1, req.target_id, 'media_item_target')
JOIN checklist.media_records src
  ON (src.project_id, src.id, src.family) = ($1, t.round_id, 'media_round')
JOIN checklist.media_records it
  ON (it.project_id, it.id, it.family) = ($1, t.item_id, 'media_item')
 AND it.round_id = src.id
JOIN checklist.media_records dec
  ON (dec.project_id, dec.id, dec.family) = ($1, req.decision_id, 'media_owner_decision')
CROSS JOIN LATERAL (
    SELECT COALESCE(checklist.retention_receipt_payload(dec.payload_id), dec.details::jsonb) AS body
) dec_raw
LEFT JOIN checklist.media_records dec_m
  ON (dec_m.project_id, dec_m.id, dec_m.family) =
     ($1, dec_raw.body->>'manifest_id', 'media_round_manifest')
LEFT JOIN checklist.media_records cur_m
  ON (cur_m.project_id, cur_m.id, cur_m.family) =
     ($1, src.details->>'manifest_id', 'media_round_manifest')
LEFT JOIN checklist.media_records def
  ON (def.project_id, def.id, def.family) =
     ($1, src.details->>'type_revision_id', 'media_review_type_revision')
ORDER BY req.ord
