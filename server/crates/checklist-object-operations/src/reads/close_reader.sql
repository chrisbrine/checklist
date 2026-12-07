UPDATE checklist.storage_holds
SET state=$2,revision=revision+1,details=jsonb_set(details,'{closed}','true')
WHERE id=$1 AND (state IS DISTINCT FROM $2 OR details->>'closed' IS DISTINCT FROM 'true')
