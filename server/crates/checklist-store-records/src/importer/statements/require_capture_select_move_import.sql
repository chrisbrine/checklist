SELECT EXISTS (SELECT FROM checklist.move_import
WHERE target_incarnation=$1 AND source_incarnation=$2 AND source_snapshot=$3
  AND source_fence=$4 AND manifest_digest=$5 AND target_build=$6 AND bucket=$7
  AND source_fence_digest=$8 AND source_capture_manifest=$9 AND object_namespace=$10
  AND staging_budget=$11)
