WITH candidates AS (
    SELECT o.*,
           CASE WHEN link.original THEN link.attachment_id END AS attachment_id,
           CASE WHEN link.original THEN link.attachment_revision END AS attachment_revision,
           link.link_count,
           link.foreign_reference, link.original, link.protected_attachment
      FROM checklist.objects o
      CROSS JOIN LATERAL (
        SELECT min(a.id::text) FILTER (WHERE exact.original) AS attachment_id,
               (max(a.revision) FILTER (WHERE exact.original))::bigint AS attachment_revision,
               count(*) FILTER (WHERE r.active) AS link_count,
               bool_or(r.active AND (
                    r.project_id IS DISTINCT FROM $1 OR r.ticket_id IS DISTINCT FROM $2
                    OR ($3 AND r.ref_kind<>'attachment')
                    OR (NOT $3 AND NOT r.ref_id=ANY($4)))) AS foreign_reference,
               count(*) FILTER (WHERE exact.original) = 1 AS original,
               bool_or(a.keep_original OR a.mode<>'managed'
                   OR a.details ? 'media_capture_history'
                   OR EXISTS(SELECT FROM checklist.storage_holds h
                      WHERE h.project_id=a.project_id AND h.attachment_id=a.id AND h.state='active'
                        AND (h.expires_at IS NULL OR h.expires_at>statement_timestamp()))
                   OR ($3 AND EXISTS(SELECT FROM checklist.epic_incoming_refs e
                      WHERE e.target=a.id AND e.source_kind='record'
                        AND (e.source_project_id IS DISTINCT FROM $1 OR e.source_id NOT IN (
                            checklist.epic_reference_source_id('attachments','record',to_jsonb(a)),
                            checklist.epic_reference_source_id('tickets','record',jsonb_build_object('id',$2)),
                            checklist.epic_reference_source_id('objects','record',to_jsonb(o)),
                            checklist.epic_reference_source_id('object_references','record',to_jsonb(r))
                        ))))
               ) AS protected_attachment
        FROM checklist.object_references r
        LEFT JOIN checklist.attachments a ON (a.project_id,a.id)=(r.project_id,r.ref_id)
        CROSS JOIN LATERAL (
            SELECT r.active AND r.ref_kind='attachment' AND r.project_id=$1 AND r.ticket_id=$2
               AND r.representation='original' AND a.task_id=$2 AND a.mode='managed' AND NOT a.unlinked
               AND a.availability='available' AND (a.size,a.sha256)=(o.size,o.sha256) AS original
        ) exact
        WHERE r.object_id=o.id
      ) link
     WHERE o.project_id=$1 AND o.ticket_id=$2 AND o.bucket_role='managed'
       AND o.state='available' AND (NOT $3 OR link.original)
       AND ($8::uuid IS NULL OR o.id=$8)
)
SELECT o.id AS object_id,o.revision::bigint,o.size::bigint,encode(o.sha256,'hex') AS sha256,
       o.kind,o.attachment_id,o.attachment_revision,
       CASE
         WHEN o.hold OR o.protected_attachment THEN 'held'
         WHEN o.foreign_reference OR ($3 AND o.link_count<>1) THEN 'shared_reference'
         WHEN EXISTS (SELECT FROM checklist.epic_incoming_refs e
           WHERE e.source_kind='record' AND e.target IN (o.id::text,o.object_key)
             AND NOT (e.source_id=ANY($7))
             AND e.source_id<>checklist.epic_reference_source_id('objects','record',jsonb_build_object('id',o.id))
             AND NOT EXISTS (SELECT FROM checklist.object_references own
               WHERE own.object_id=o.id AND own.project_id=$1 AND own.ticket_id=$2
                 AND (NOT own.active OR ($3 AND own.ref_kind='attachment') OR own.ref_id=ANY($4))
                 AND e.source_id=checklist.epic_reference_source_id('object_references','record',to_jsonb(own))))
           THEN 'shared_reference'
         WHEN EXISTS (SELECT FROM checklist.epic_unproven_sources) THEN 'reference_unproved'
         WHEN EXISTS (SELECT FROM checklist.storage_holds h
             WHERE h.object_id=o.id AND h.state='active'
               AND (h.expires_at IS NULL OR h.expires_at>statement_timestamp())) THEN 'active_hold'
         WHEN EXISTS (SELECT FROM checklist.transfer_grants g
             WHERE g.object_id=o.id AND g.method='GET' AND (g.expires_at>statement_timestamp() OR EXISTS (SELECT FROM checklist.transfer_admissions d WHERE d.grant_id=g.id AND d.finished_at IS NULL AND d.deadline>statement_timestamp())))
             THEN 'active_reader'
         WHEN EXISTS (SELECT FROM checklist.backup_capture_barriers b
             WHERE b.state IN ('draining','capturing')) THEN 'backup_capture'
         WHEN EXISTS (SELECT FROM checklist.object_removal_intents r
             WHERE r.object_id=o.id AND r.state IN ('copying','verified','admitted') AND (r.id IS DISTINCT FROM $6 OR r.state='admitted')) THEN 'removal_in_flight'
         WHEN NOT $3 AND NOT EXISTS (SELECT FROM checklist.backup_objects b
             JOIN checklist.cleanup_backup_generations g ON g.id=b.backup_id
             WHERE b.object_id=o.id AND (b.size,b.sha256)=(o.size,o.sha256)) THEN 'backup_required'
         ELSE (
             -- Prove the exact byte targets separately from logical preview retention.
             SELECT CASE
                 WHEN $3 AND bool_or(checklist.retention_references(p.details,ARRAY[o.attachment_id])
                    OR checklist.retention_references(body.doc,ARRAY[o.attachment_id])) THEN 'held'
                 WHEN bool_or(checklist.retention_references(p.details,ARRAY[o.id::text,o.object_key])
                    OR checklist.retention_references(body.doc,ARRAY[o.id::text,o.object_key])) THEN 'shared_reference'
                 WHEN bool_or(p.payload_id IS NOT NULL AND body.doc IS NULL) THEN 'reference_unproved'
             END
             FROM checklist.cleanup_previews p
             CROSS JOIN LATERAL (
                 SELECT checklist.retention_receipt_payload(p.payload_id) AS doc OFFSET 0
             ) body
             WHERE p.project_id=$1 AND (p.payload_id IS NOT NULL OR p.details<>'{}'::jsonb)
         )
       END AS reason
  FROM candidates o ORDER BY o.id LIMIT $5
