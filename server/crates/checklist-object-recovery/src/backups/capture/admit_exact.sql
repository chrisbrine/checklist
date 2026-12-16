SELECT EXISTS(
    SELECT FROM checklist.objects
    WHERE id=$1 AND bucket_role='operator_recovery' AND bucket=$2 AND object_key=$3
      AND sha256=$4 AND size=$5 AND provider_version IS NULL
      AND state IN ('verifying','available')
)
