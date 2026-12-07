UPDATE checklist.attempts
SET revision=revision+1,token_verifier=NULL,token_epoch=token_epoch+1,details=details || $3::jsonb
WHERE project_id=$1 AND id=$2 AND details->>$4::text IS DISTINCT FROM $5
RETURNING revision::bigint
