SELECT id::text FROM checklist.media_records WHERE project_id=$1 AND family='media_review_context'
AND details->>'kind' IN ('project_approval','instruction') ORDER BY storage_order
