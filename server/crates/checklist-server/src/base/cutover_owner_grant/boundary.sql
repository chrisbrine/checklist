SELECT boundary.semantic_write_seen, boundary.external_effect_admitted
FROM checklist.installation installation
JOIN checklist.promotion_boundary boundary ON boundary.target_incarnation=installation.incarnation
JOIN checklist.move_import movement ON movement.target_incarnation=installation.incarnation
  AND movement.source_snapshot=boundary.source_snapshot_id
  AND movement.source_fence=boundary.source_fence_id
WHERE installation.server_id=$1 AND installation.incarnation=$2
  AND installation.admission_mode='writable' AND boundary.promoted_at IS NOT NULL
  AND movement.projected_digest IS NOT NULL AND movement.namespace_verified
  AND movement.approved_evidence=$3
  AND NOT pg_is_in_recovery()
  AND current_setting('transaction_read_only')='off'
  AND current_setting('server_encoding')='UTF8'
  AND current_setting('fsync')='on' AND current_setting('full_page_writes')='on'
FOR UPDATE OF installation, boundary
