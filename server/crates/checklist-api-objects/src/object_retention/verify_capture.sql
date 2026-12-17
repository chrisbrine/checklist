SELECT EXISTS(
  SELECT FROM checklist.backup_capture_barriers c
  JOIN checklist.backup_generations g ON g.id = c.backup_id
  JOIN checklist.objects m ON m.id = c.manifest_part
  JOIN checklist.objects d ON d.id = c.database_part
  WHERE c.backup_id = $1 AND c.state = 'capturing' AND c.manifest_part = $2
    AND m.sha256 = $3 AND m.state = 'available' AND d.state = 'available'
    AND d.sha256 = c.source_snapshot_digest
    AND CASE WHEN g.storage_format = 'incremental_v2' THEN
        NOT EXISTS(SELECT FROM checklist.backup_capture_locators l
                   WHERE l.backup_id = c.backup_id AND l.released_at IS NULL)
        AND (SELECT count(*) FROM checklist.backup_generation_deltas d
             WHERE d.backup_id = c.backup_id AND d.change = 'added')
          = (SELECT count(*) FROM checklist.backup_objects b WHERE b.backup_id = c.backup_id)
    ELSE
        (SELECT count(*) FROM checklist.backup_objects b WHERE b.backup_id = c.backup_id) = $4
        AND (SELECT count(*) FROM checklist.backup_capture_locators l
             WHERE l.backup_id = c.backup_id AND l.released_at IS NULL) = $4
    END
)
