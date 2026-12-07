UPDATE checklist.promotion_boundary SET promoted_at=clock_timestamp()
WHERE source_snapshot_id=$1 AND source_fence_id=$2 AND target_incarnation=$3
  AND promoted_at IS NULL AND NOT semantic_write_seen AND NOT external_effect_admitted
  AND NOT EXISTS (SELECT FROM checklist.events_default)
RETURNING promoted_at
