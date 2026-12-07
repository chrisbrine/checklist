SELECT EXISTS (SELECT FROM checklist.events WHERE id=$1 AND kind='backup_created'
AND actor=$2 AND project_id::text IS NOT DISTINCT FROM $3 AND payload->>'command_id'=$4
AND payload->>'operation_id'=$5 AND payload->>'manifest_sha256'=$6)
