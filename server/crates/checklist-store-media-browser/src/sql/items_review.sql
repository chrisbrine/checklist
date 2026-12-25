-- Statement 2 of MediaItems: batched target, candidates, newest-100 suggestions and decision for page rows.
WITH page_req AS MATERIALIZED (
    SELECT req.ord, req.item_id, req.target_id, req.decision_id
    FROM unnest($3::text[], $4::text[], $5::text[]) WITH ORDINALITY AS req(item_id, target_id, decision_id, ord)
)
SELECT req.item_id,
       COALESCE(checklist.retention_receipt_payload(t.payload_id), t.details::jsonb) AS target_body,
       COALESCE(cands.list, '[]'::jsonb) AS candidates_json,
       COALESCE(sugs.list, '[]'::jsonb) AS suggestions_json,
       CASE WHEN d.id IS NOT NULL THEN
           COALESCE(checklist.retention_receipt_payload(d.payload_id), d.details::jsonb)
       END AS decision_body,
       CASE WHEN d.id IS NOT NULL THEN
           COALESCE(
               d.details->>'created_at',
               to_char(d.authored_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
           )
       END AS decision_created_at
FROM page_req req
JOIN checklist.media_records t
  ON (t.project_id, t.id, t.family) = ($1, req.target_id, 'media_item_target')
 AND t.item_id = req.item_id
CROSS JOIN LATERAL (
    SELECT COALESCE(checklist.retention_receipt_payload(t.payload_id), t.details::jsonb) AS body
) tb
LEFT JOIN checklist.media_records d
  ON req.decision_id IS NOT NULL
 AND (d.project_id, d.id, d.family) = ($1, req.decision_id, 'media_owner_decision')
 AND d.item_id = req.item_id
LEFT JOIN LATERAL (
    SELECT jsonb_agg(
        jsonb_build_object(
            'id', m.id,
            'body', COALESCE(checklist.retention_receipt_payload(m.payload_id), m.details::jsonb)
        ) ORDER BY c.place
    ) AS list
    FROM jsonb_path_query(tb.body, '$.candidate_ids[*]') WITH ORDINALITY AS c(id, place)
    JOIN checklist.media_records m
      ON (m.project_id, m.id, m.family) = ($1, c.id#>>'{}', 'media_candidate')
) cands ON true
LEFT JOIN LATERAL (
    SELECT jsonb_agg(
        jsonb_build_object(
            'id', s.id,
            'created_at', COALESCE(
                s.details->>'created_at',
                to_char(s.authored_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
            ),
            'body', COALESCE(checklist.retention_receipt_payload(s.payload_id), s.details::jsonb)
        ) ORDER BY s.storage_order DESC
    ) AS list
    FROM (
        SELECT s.id, s.details, s.payload_id, s.authored_at, s.storage_order
        FROM checklist.media_records s
        WHERE s.project_id = $1 AND s.family = 'media_suggestion'
          AND s.round_id = $2 AND s.item_id = req.item_id
        ORDER BY s.storage_order DESC LIMIT 100
    ) s
) sugs ON true
ORDER BY req.ord
