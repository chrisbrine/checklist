-- Statement 7 of MediaExamples: batched managed originals verification matching managed_original.sql.
SELECT req.target_id,
       o.id::text AS reference_id,
       o.object_version::text AS version,
       encode(o.sha256, 'hex') AS sha256,
       left(o.display_name, 512) AS filename,
       o.size::text AS size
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
          SELECT 1 FROM checklist.object_removal_intents d
          WHERE d.object_id = o.id AND d.state = 'admitted'
      )
