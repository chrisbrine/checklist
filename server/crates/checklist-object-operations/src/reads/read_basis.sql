SELECT expires_at,details::jsonb FROM checklist.storage_holds
WHERE project_id=$1 AND id=$2 AND kind='reader' AND state='active'
  AND object_id=$3 AND owner_reference_id=$4 AND attachment_id=$5 AND expires_at>clock_timestamp()
FOR SHARE
