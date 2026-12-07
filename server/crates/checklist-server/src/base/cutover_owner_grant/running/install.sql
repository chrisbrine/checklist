SELECT true
FROM checklist.installation installation
JOIN checklist.promotion_boundary boundary ON boundary.target_incarnation=installation.incarnation
WHERE installation.server_id=$1 AND installation.incarnation=$2
  AND installation.admission_mode='writable' AND boundary.promoted_at IS NOT NULL
  AND boundary.semantic_write_seen
  AND NOT pg_is_in_recovery()
  AND current_setting('transaction_read_only')='off'
  AND current_setting('server_encoding')='UTF8'
  AND current_setting('fsync')='on' AND current_setting('full_page_writes')='on'
FOR UPDATE OF installation, boundary
