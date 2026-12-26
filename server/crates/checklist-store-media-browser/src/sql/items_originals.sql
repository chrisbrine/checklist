-- Statement 3 of MediaItems / Statement 2 of MediaItemRead: batched managed + held originals without locks.
SELECT 'managed'::text AS kind,
       req.target_id,
       o.id::text AS lookup_key,
       o.id::text AS reference_id,
       NULL::text AS attachment_id,
       o.object_version::text AS version,
       encode(o.sha256, 'hex') AS sha256,
       left(o.display_name, 512) AS filename,
       o.size::text AS size,
       true AS available
FROM unnest($2::text[], $3::uuid[], $4::text[], $5::bigint[], $6::bigint[], $7::text[])
     AS req(target_id, object_id, ticket_id, object_version, size, sha256)
JOIN checklist.object_references r
  ON r.project_id = $1 AND r.ref_kind = 'media_item_target' AND r.ref_id = req.target_id
 AND r.representation = 'original' AND r.active AND r.object_id = req.object_id
JOIN checklist.objects o
  ON o.id = r.object_id AND o.project_id = r.project_id
 AND o.ticket_id IS NOT DISTINCT FROM r.ticket_id
 AND o.ticket_id IS NOT DISTINCT FROM req.ticket_id
 AND o.object_version = req.object_version AND o.size = req.size
 AND encode(o.sha256, 'hex') = req.sha256
 AND o.bucket_role = 'managed' AND o.kind = 'media'
 AND o.state = 'available' AND o.provider_version IS NULL
WHERE NOT EXISTS (
          SELECT 1 FROM checklist.tickets t
          WHERE (t.project_id, t.id) = (o.project_id, o.ticket_id) AND (t.trashed OR t.purged)
      )
  AND NOT EXISTS (
          SELECT 1 FROM checklist.object_removal_intents d
          WHERE d.object_id = o.id AND d.state = 'admitted'
      )
UNION ALL
SELECT 'held'::text AS kind,
       req.target_id,
       req.hold_id::text AS lookup_key,
       o.id::text AS reference_id,
       h.attachment_id::text AS attachment_id,
       o.object_version::text AS version,
       encode(o.sha256, 'hex') AS sha256,
       left(o.display_name, 512) AS filename,
       o.size::text AS size,
       (o.kind <> 'project_icon' AND o.state = 'available' AND o.provider_version IS NULL
        AND NOT EXISTS (
            SELECT 1 FROM checklist.object_removal_intents d
            WHERE d.object_id = o.id AND d.state = 'admitted'
        )) AS available
FROM unnest($8::text[], $9::text[], $10::text[]) AS req(target_id, hold_id, owner_ref)
JOIN checklist.storage_holds h
  ON h.id = req.hold_id AND h.project_id = $1
 AND h.owner_reference_id = req.owner_ref
 AND h.state = 'active' AND (h.expires_at IS NULL OR h.expires_at > clock_timestamp())
 AND h.attachment_id IS NOT NULL
JOIN checklist.objects o
  ON o.id = h.object_id AND o.project_id = h.project_id AND o.bucket_role = 'managed'
