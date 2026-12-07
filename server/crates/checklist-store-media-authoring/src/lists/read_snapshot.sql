SELECT payload_id FROM checklist.query_snapshots
WHERE id=$1 AND scope_sha256=$2 AND query_sha256=$3
  AND expires_at>statement_timestamp()
