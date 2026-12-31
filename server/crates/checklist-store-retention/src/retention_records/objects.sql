, candidates AS (
    SELECT o.*,
           CASE WHEN link.original THEN link.attachment_id END AS attachment_id,
           CASE WHEN link.original THEN link.attachment_revision END AS attachment_revision,
           link.link_count,
           link.foreign_reference, link.original, link.protected_attachment
      FROM target_objects o
      CROSS JOIN LATERAL (
        SELECT min(a.id::text) FILTER (WHERE exact.original) AS attachment_id,
               (max(a.revision) FILTER (WHERE exact.original))::bigint AS attachment_revision,
               count(*) FILTER (WHERE r.active AND NOT exact.series_head) AS link_count,
               bool_or(r.active AND NOT exact.series_head AND (
                    r.project_id IS DISTINCT FROM $1 OR r.ticket_id IS DISTINCT FROM $2
                    OR ($3 AND r.ref_kind<>'attachment')
                    OR (NOT $3 AND NOT r.ref_id=ANY($4)))) AS foreign_reference,
               count(*) FILTER (WHERE exact.original) = 1 AS original,
               bool_or(r.ref_kind='attachment' AND (a.keep_original OR a.mode<>'managed'
                   OR a.details ? 'media_capture_history'
                   OR EXISTS(SELECT FROM checklist.storage_holds h
                      WHERE h.project_id=a.project_id AND h.attachment_id=a.id AND h.state='active'
                        AND (h.expires_at IS NULL OR h.expires_at>statement_timestamp()))
                   OR ($3 AND EXISTS(
                      SELECT FROM (
                          SELECT e.source_kind, e.source_project_id, e.source_id
                          FROM checklist.epic_refs_to_values(a.id) e
                          UNION ALL
                          SELECT e.source_kind, e.source_project_id, e.source_id
                          FROM (SELECT d.target::text AS target
                                FROM (SELECT t.id, t.target FROM checklist.epic_ref_targets t WHERE t.target=a.id OFFSET 0) d
                                WHERE EXISTS (SELECT 1 FROM checklist.epic_ref_shape_keys h WHERE h.target=d.id) LIMIT 1) sk
                          CROSS JOIN LATERAL checklist.epic_refs_to_keys_if_any(sk.target) e
                      ) e
                      WHERE e.source_kind='record'
                        AND (e.source_project_id IS DISTINCT FROM $1 OR e.source_id NOT IN (
                            checklist.epic_reference_source_id('attachments','record',to_jsonb(a)),
                            checklist.epic_reference_source_id('tickets','record',jsonb_build_object('id',$2)),
                            checklist.epic_reference_source_id('objects','record',to_jsonb(o)),
                            checklist.epic_reference_source_id('object_references','record',jsonb_build_object(
                                'object_id',o.id,'ref_kind','object_series','ref_id',o.object_series_id,'representation','current')),
                            checklist.epic_reference_source_id('object_references','record',to_jsonb(r))
                        ))))
               )) AS protected_attachment
        FROM checklist.object_references r
        LEFT JOIN checklist.attachments a ON (a.project_id,a.id)=(r.project_id,r.ref_id)
        CROSS JOIN LATERAL (
            SELECT r.active AND r.ref_kind='attachment' AND r.project_id=$1 AND r.ticket_id=$2
               AND r.representation='original' AND a.task_id=$2 AND a.mode='managed' AND NOT a.unlinked
               AND a.availability='available' AND (a.size,a.sha256)=(o.size,o.sha256) AS original,
               (r.ref_kind='object_series' AND r.representation='current'
                AND r.ref_id=o.object_series_id::text
                AND r.project_id IS NOT DISTINCT FROM o.project_id
                AND r.ticket_id IS NOT DISTINCT FROM o.ticket_id) AS series_head
        ) exact
        WHERE r.object_id=o.id
      ) link
)
SELECT (NOT $3 OR o.original) AS included,
       o.id AS object_id,o.object_key,o.revision::bigint,o.size::bigint,encode(o.sha256,'hex') AS sha256,
       o.kind,o.attachment_id,o.attachment_revision,
       CASE
         WHEN o.hold OR o.protected_attachment THEN 'held'
         WHEN o.foreign_reference OR ($3 AND o.link_count<>1) THEN 'shared_reference'
         WHEN EXISTS (SELECT FROM (VALUES (o.id::text),(o.object_key::text)) named(name)
           CROSS JOIN LATERAL (
               SELECT e.source_kind, e.source_project_id, e.source_id
               FROM checklist.epic_refs_to_values(named.name) e
               UNION ALL
               SELECT e.source_kind, e.source_project_id, e.source_id
               FROM (SELECT d.target::text AS target
                     FROM (SELECT t.id, t.target FROM checklist.epic_ref_targets t WHERE t.target=named.name OFFSET 0) d
                     WHERE EXISTS (SELECT 1 FROM checklist.epic_ref_shape_keys h WHERE h.target=d.id) LIMIT 1) sk
               CROSS JOIN LATERAL checklist.epic_refs_to_keys_if_any(sk.target) e
           ) e
           WHERE e.source_kind='record'
             AND NOT (e.source_project_id IS NOT DISTINCT FROM $1 AND e.source_id=ANY($7))
             AND e.source_id<>checklist.epic_reference_source_id('objects','record',jsonb_build_object('id',o.id))
             AND NOT EXISTS (SELECT FROM checklist.object_references own
               WHERE own.object_id=o.id AND own.project_id=$1 AND own.ticket_id=$2
                 AND (NOT own.active OR ($3 AND own.ref_kind='attachment') OR own.ref_id=ANY($4)
                      OR (own.ref_kind='object_series' AND own.representation='current'
                          AND own.ref_id=o.object_series_id::text))
                 AND e.source_id=checklist.epic_reference_source_id('object_references','record',to_jsonb(own))))
           THEN 'shared_reference'
         WHEN EXISTS (SELECT FROM checklist.epic_unproven_sources
           WHERE source_kind<>'record' OR reason<>'payload_too_large' OR source_project_id IS NULL)
           THEN 'reference_unproved'
         WHEN EXISTS (SELECT FROM checklist.storage_holds h
             WHERE h.object_id=o.id AND h.state='active'
               AND (h.expires_at IS NULL OR h.expires_at>statement_timestamp())) THEN 'active_hold'
         WHEN EXISTS (SELECT FROM checklist.transfer_grants g
             WHERE g.object_id=o.id AND g.method='GET' AND (g.expires_at>statement_timestamp() OR EXISTS (SELECT FROM checklist.transfer_admissions d WHERE d.grant_id=g.id AND d.finished_at IS NULL AND d.deadline>statement_timestamp())))
             THEN 'active_reader'
         WHEN EXISTS (SELECT FROM checklist.backup_capture_barriers b
             JOIN checklist.backup_generations bg ON bg.id=b.backup_id
             WHERE b.state='draining'
                OR (b.state='capturing' AND bg.storage_format='full_v1'))
           OR EXISTS (SELECT FROM checklist.backup_capture_locators c
             WHERE c.object_id=o.id AND c.released_at IS NULL) THEN 'backup_capture'
         WHEN EXISTS (SELECT FROM checklist.object_removal_intents r
             WHERE r.object_id=o.id AND r.state IN ('copying','verified','admitted') AND (r.id IS DISTINCT FROM $6 OR r.state='admitted')) THEN 'removal_in_flight'
         WHEN NOT $3 AND NOT EXISTS (SELECT FROM checklist.backup_objects b
             JOIN checklist.cleanup_backup_generations g ON g.id=b.backup_id
             WHERE b.object_id=o.id AND (b.size,b.sha256)=(o.size,o.sha256))
           AND NOT checklist.object_sealed_backup_exists(o.id,o.size,o.sha256) THEN 'backup_required'
       END AS reason
  FROM candidates o ORDER BY o.id LIMIT $5
