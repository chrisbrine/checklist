-- Resolve a retained attachment-backed media original held by the target under share lock.
SELECT o.id,
       o.bucket,
       o.object_key AS key,
       o.object_version::bigint AS version,
       o.display_name AS name,
       o.size::bigint AS size,
       encode(o.sha256, 'hex') AS sha256
FROM checklist.storage_holds h
JOIN checklist.objects o
  ON o.id = h.object_id AND o.project_id = h.project_id
WHERE h.project_id = $1
  AND h.id = ANY($2::text[])
  AND h.owner_reference_id = $3
  AND h.object_id = $4
  AND h.state = 'active'
  AND (h.expires_at IS NULL OR h.expires_at > clock_timestamp())
  AND h.attachment_id IS NOT NULL
  AND o.bucket_role = 'managed'
  AND o.kind <> 'project_icon'
  AND o.state = 'available'
  AND o.provider_version IS NULL
  AND o.object_version = $5
  AND encode(o.sha256, 'hex') = $6
  AND NOT EXISTS (
      SELECT 1 FROM checklist.object_removal_intents d
      WHERE d.object_id = o.id AND d.state = 'admitted'
  )
ORDER BY h.id
LIMIT 1
FOR SHARE OF h, o
