SELECT EXISTS(SELECT FROM checklist.media_records
WHERE project_id=$1 AND id=$2 AND family='media_owner_decision'
AND (origin='owner_verified' AND owner_proof_id IS NOT NULL OR origin='human_ui'))
