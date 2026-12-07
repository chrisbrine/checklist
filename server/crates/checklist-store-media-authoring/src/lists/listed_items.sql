 AS (
 SELECT i.id::text AS id, i.revision::bigint AS revision, t.id::text AS target_id,
        m.target_revision, m.review_basis_signature, t.details->'metadata' AS metadata,
        t.details->>'title' AS title, COALESCE((i.details->>'order')::bigint,0) AS item_order,
        COALESCE(d.id::text,'') AS decision_id,
        CASE
            WHEN d.details->>'disposition' = 'withdrawn' THEN 'pending'
            WHEN m.item_id IS NULL THEN 'pending'
            WHEN d.id IS NULL AND i.details ? 'stale_predecessor_decision_id' THEN 'stale'
            WHEN d.id IS NULL THEN 'pending'
            WHEN d.details->>'review_basis_signature' IS DISTINCT FROM m.review_basis_signature THEN 'stale'
            ELSE COALESCE(d.details->>'disposition','pending')
        END AS disposition,
        i.project_id AS project_id, i.round_id AS round_id,
        d.details->>'disposition' AS decision_disposition, d.details->>'note' AS decision_note,
        t.details->>'review_basis_signature' AS basis, t.details->>'published_from_target_id' AS lineage
 FROM checklist.media_records i
 LEFT JOIN member m ON m.item_id=i.id
 JOIN checklist.media_records t ON t.id=COALESCE(m.target_id,i.details->>'draft_target_id')
      AND t.family='media_item_target' AND t.item_id=i.id AND t.project_id=i.project_id
 LEFT JOIN checklist.media_records d ON d.id=i.details->>'last_decision_id'
      AND d.family='media_owner_decision' AND d.item_id=i.id AND d.project_id=i.project_id
 WHERE i.family='media_item' AND i.state IS DISTINCT FROM 'tombstone' AND i.state IS DISTINCT FROM 'deleted'
