UPDATE checklist.backup_capture_barriers SET state='capturing',source_head=$2,
       source_snapshot_digest=$3,database_part=$4,capture_metadata=$5
WHERE backup_id=$1 AND state='draining'
