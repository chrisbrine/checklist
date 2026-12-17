SELECT bucket,object_key,size::bigint FROM checklist.objects
WHERE id=$1 AND project_id=$2 AND object_version=$3 AND sha256=$4
  AND ticket_id IS NULL AND kind='project_icon' AND state='available'
  AND bucket_role='managed' AND provider_version IS NULL AND size>0 FOR SHARE
