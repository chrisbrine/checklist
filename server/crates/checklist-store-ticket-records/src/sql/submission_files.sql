-- Batched attachment and managed-original lookup for all files referenced by one submission (CL-921).
-- Always executes as ONE statement regardless of whether the submission has 1 or 1,000 files.
-- $1 project_id, $2 task_id, $3 attachment_ids (text[]).
SELECT a.id::text AS id,
       a.name AS name,
       a.unlinked AS unlinked,
       a.availability AS availability,
       encode(a.sha256, 'hex') AS att_sha256,
       original.object_version::bigint AS object_version,
       original.sha256 AS object_sha256
FROM checklist.attachments a
LEFT JOIN LATERAL (
    SELECT o.object_version,
           encode(o.sha256, 'hex') AS sha256
    FROM checklist.object_references r
    JOIN checklist.objects o ON o.id = r.object_id
    WHERE r.project_id = a.project_id AND r.ref_kind = 'attachment'
      AND r.ref_id = a.id AND r.active
      AND r.ticket_id = a.task_id AND r.representation = 'original'
      AND o.project_id = r.project_id AND o.ticket_id = r.ticket_id
      AND o.state = 'available' AND o.bucket_role = 'managed' AND o.provider_version IS NULL
    ORDER BY o.object_version DESC, o.id
    LIMIT 1
) original ON NOT a.unlinked
WHERE a.project_id = $1 AND a.task_id = $2 AND a.id = ANY($3::text[])
