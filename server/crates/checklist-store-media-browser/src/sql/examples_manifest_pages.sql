-- Statement 4 of MediaExamples: manifest pages streamed in order for digest + membership verification.
SELECT req.round_id,
       req.manifest_id,
       (p.details->>'ordinal')::bigint AS ordinal,
       COALESCE(checklist.retention_receipt_payload(p.payload_id), p.details::jsonb) AS body
FROM unnest($2::text[], $3::text[]) AS req(round_id, manifest_id)
JOIN checklist.media_records p
  ON p.project_id = $1 AND p.round_id = req.round_id
 AND p.family = 'media_round_manifest_page'
 AND p.details->>'manifest_id' = req.manifest_id
ORDER BY req.round_id, req.manifest_id, (p.details->>'ordinal')::bigint NULLS FIRST
