SELECT id::text, count(*) OVER()
FROM checklist.storage_jobs
WHERE project_id = $1 AND task_id = $2
  AND kind IN ('archive_cleanup', 'ticket_object_delete')
  AND state IN ('queued', 'running', 'suspended', 'failed', 'completed', 'canceled')
ORDER BY storage_order DESC
LIMIT 20
