SELECT EXISTS(
  SELECT FROM checklist.backup_capture_barriers b
  JOIN checklist.backup_generations g ON g.id = b.backup_id
  WHERE b.state = 'draining'
     OR (b.state = 'capturing' AND g.storage_format = 'full_v1')
)
