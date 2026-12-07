WITH members AS (
    SELECT value->>'item_id' AS item_id,value->>'target_id' AS target_id,
           value->'review_basis_signature' AS review_basis_signature
    FROM jsonb_array_elements($3::jsonb)
), readiness AS (
    SELECT m.*,d.id AS decision_id,d.payload_id IS NOT NULL AS has_payload,
        d.details->'no_follow_up_reason' AS reason,
        CASE WHEN i.id IS NULL THEN 'stale'
             WHEN d.details->>'disposition'='withdrawn' THEN 'pending'
             WHEN d.id IS NULL AND i.details ? 'stale_predecessor_decision_id' THEN 'stale'
             WHEN jsonb_typeof(i.details->'last_decision_id') IS DISTINCT FROM 'string' THEN 'pending'
             WHEN d.id IS NULL OR d.details->'review_basis_signature' IS DISTINCT FROM m.review_basis_signature
                OR coalesce(d.details->>'disposition','') NOT IN ('accepted','excluded','changes_requested','needs_look') THEN 'stale'
             WHEN d.details->>'disposition'='changes_requested' AND NOT EXISTS (
                 SELECT FROM checklist.media_records l WHERE l.project_id=$1 AND l.family='media_rework_link'
                     AND l.details->>'decision_id'=d.id
             ) THEN 'check_follow_up'
        END AS state
    FROM members m LEFT JOIN checklist.media_records i
        ON i.project_id=$1 AND i.round_id=$2 AND i.family='media_item' AND i.id=m.item_id
    LEFT JOIN checklist.media_records d ON d.project_id=i.project_id AND d.round_id=i.round_id
        AND d.item_id=i.id AND d.family='media_owner_decision' AND d.id=i.details->>'last_decision_id'
)
SELECT to_jsonb(readiness) FROM readiness WHERE state IS NOT NULL ORDER BY item_id
