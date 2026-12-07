EXISTS (SELECT 1 FROM checklist.media_records s WHERE s.project_id=l.project_id
    AND s.round_id=l.round_id AND s.item_id=l.id AND s.family='media_suggestion'
    AND s.details->>'review_basis_signature'=l.basis
    AND (s.details->>'target_id'=l.target_id OR
        (s.details->>'target_phase'='draft' AND s.details->>'target_id'=l.lineage))
    AND (s.details->>'disposition' NOT IN ('changes_requested','needs_look')
        OR (l.target_id<>ALL(
