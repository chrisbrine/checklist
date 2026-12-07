SELECT id::text,state FROM checklist.media_records WHERE project_id=$1
AND family='media_review_type' AND (details->>'starter_id'=$2 OR
  lower(details->>'title') IN (lower($3),lower($4))) ORDER BY storage_order LIMIT 1
