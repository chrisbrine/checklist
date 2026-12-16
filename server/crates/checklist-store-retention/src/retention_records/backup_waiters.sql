-- Re-arm completed jobs whose retained items wait only for a backup that the
-- verified generation with cleanup proof order $1 now covers; at most $2 jobs.
-- `storage_job_items_backup_wait_idx` finds the waiting items.
WITH selected AS (
  SELECT j.id FROM checklist.storage_jobs j
  WHERE (j.kind='ticket_object_delete' OR j.cause='media_round_delete') AND j.state='completed'
    AND COALESCE(j.last_backup_proof_order,0)<$1 AND EXISTS (
       SELECT FROM checklist.storage_job_items i JOIN checklist.backup_objects b
       ON i.object_id=b.object_id AND (i.size,i.sha256)=(b.size,b.sha256)
       JOIN checklist.cleanup_backup_generations g ON g.id=b.backup_id
       WHERE i.job_id=j.id AND i.state='retained' AND i.reason='backup_required'
         AND g.cleanup_proof_order=$1
    )
  ORDER BY j.updated_at,j.id LIMIT $2 FOR UPDATE OF j SKIP LOCKED
), reset AS (
  UPDATE checklist.storage_job_items i SET state='pending',reason=NULL
  FROM selected s,checklist.backup_objects b,checklist.cleanup_backup_generations g
  WHERE i.job_id=s.id AND i.state='retained' AND i.reason='backup_required'
    AND i.object_id=b.object_id AND (i.size,i.sha256)=(b.size,b.sha256)
    AND b.backup_id=g.id AND g.cleanup_proof_order=$1 RETURNING i.job_id,i.size,i.ordinal
), pages AS (
  UPDATE checklist.storage_job_descriptor_pages p SET last_backup_proof_order=$1
  WHERE p.job_id IN (SELECT job_id FROM reset)
    AND EXISTS(SELECT FROM reset r WHERE p.job_id=r.job_id AND r.ordinal>=p.first_item
       AND r.ordinal < p.first_item+p.item_count)
), totals AS (SELECT job_id,count(*) AS items,sum(size) AS bytes FROM reset GROUP BY job_id)
UPDATE checklist.storage_jobs j SET state='queued',completed_at=NULL,
    updated_at=clock_timestamp(),revision=revision+1,last_backup_proof_order=$1,
    processed_count=processed_count-totals.items,retained_bytes=retained_bytes-totals.bytes,
    summary=summary||jsonb_build_object(
        'pending_count',COALESCE((summary->>'pending_count')::bigint,0)+totals.items,
        'pending_bytes',COALESCE((summary->>'pending_bytes')::bigint,0)+totals.bytes,
        'retained_count',COALESCE((summary->>'retained_count')::bigint,totals.items)-totals.items,
        'retained_bytes',retained_bytes-totals.bytes,
        'retained_reasons',COALESCE(summary->'retained_reasons','{}'::jsonb)-'backup_required' ||
          CASE WHEN COALESCE((summary#>>'{retained_reasons,backup_required,count}')::bigint,0)>totals.items
               THEN jsonb_build_object('backup_required',jsonb_build_object(
                   'count',(summary#>>'{retained_reasons,backup_required,count}')::bigint-totals.items,
                   'bytes',(summary#>>'{retained_reasons,backup_required,bytes}')::bigint-totals.bytes))
               ELSE '{}'::jsonb END)
FROM totals WHERE j.id=totals.job_id RETURNING j.project_id::text,j.id::text
