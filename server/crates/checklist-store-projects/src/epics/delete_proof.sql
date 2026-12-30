-- CL-768: the Epic deletion reference proof. $1 project, $2 Epic ID, $3 every target (the Epic
-- and its history event IDs), $4 the history event IDs. Returns (any source unproven, any edge
-- to a target from a source other than the Epic record or its own history events).
-- Each key is probed alone: LIMIT 1 keeps the LATERAL a per-key nested loop, so no key count
-- plans a scan of the whole table (one wide target = ANY(...) did at about 568 keys). The
-- history set is an uncorrelated, hashed SubPlan. CL-782: epic_refs_to is inlined, so each key
-- probes epic_incoming_target_idx or, once readers use L3, the L3 dictionary and its edges.
SELECT
    EXISTS(SELECT 1 FROM checklist.epic_unproven_sources),
    EXISTS(
        SELECT 1
        FROM unnest($3::text[]) AS keys(key)
        CROSS JOIN LATERAL (
            SELECT 1
            FROM checklist.epic_refs_to_values(keys.key) r
            WHERE NOT (r.source_project_id IS NOT DISTINCT FROM $1::text
                AND ((r.source_kind = 'record' AND r.source_id = $2::text)
                  OR (r.source_kind = 'event'
                    AND r.source_id IN (SELECT unnest($4::text[]) COLLATE "C"))))
            LIMIT 1
        ) AS foreign_edge
    ) OR EXISTS(
        SELECT 1
        FROM unnest($3::text[]) AS keys(key)
        CROSS JOIN LATERAL (
            SELECT d.target::text AS key
            FROM (SELECT t.id, t.target FROM checklist.epic_ref_targets t WHERE t.target = keys.key OFFSET 0) d
            WHERE EXISTS (SELECT 1 FROM checklist.epic_ref_shape_keys h WHERE h.target = d.id)
            LIMIT 1
        ) AS sk
        CROSS JOIN LATERAL checklist.epic_refs_to_keys_if_any(sk.key) r
        WHERE NOT (r.source_project_id IS NOT DISTINCT FROM $1::text
            AND ((r.source_kind = 'record' AND r.source_id = $2::text)
              OR (r.source_kind = 'event'
                AND r.source_id IN (SELECT unnest($4::text[]) COLLATE "C"))))
    )
