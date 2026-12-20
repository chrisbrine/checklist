-- CL-773: normalize any legacy non-purged ticket rows missing priority or kind.
-- Purged tombstones keep priority = NULL and kind = NULL (retention purge contract).
UPDATE checklist.tickets
SET priority = COALESCE(priority, 'normal'),
    kind = COALESCE(kind, 'work')
WHERE NOT purged
  AND (priority IS NULL OR kind IS NULL);
