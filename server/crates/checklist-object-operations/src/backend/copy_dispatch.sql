UPDATE checklist.uploads u SET state='copy_dispatched', revision=u.revision+1
FROM checklist.objects o WHERE u.id=$1 AND u.object_id=o.id AND o.id=$7 AND u.state='copying'
  AND u.staging_key=$2 AND u.staging_version IS NULL AND u.expires_at > clock_timestamp()
  AND o.bucket=$3 AND o.object_key=$4 AND o.bucket_role='managed' AND o.state='verifying'
  AND o.provider_version IS NULL AND o.size=$5 AND o.sha256=$6
  AND NOT EXISTS (SELECT 1 FROM checklist.uploads other
                  WHERE other.object_id=o.id AND other.id<>u.id)
  AND NOT EXISTS (
    SELECT 1 FROM checklist.transfer_grants g
    JOIN checklist.transfer_admissions a ON a.grant_id=g.id
    WHERE g.upload_id=u.id AND a.finished_at IS NULL AND a.deadline > clock_timestamp()
  )
