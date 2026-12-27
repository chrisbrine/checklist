-- Unlinked attachment metadata for one ticket (CL-921 / CL-864 T8).
-- Emits metadata only: zero bytes, zero sha256, zero object version, zero media type, zero paths.
-- $1 project_id, $2 task_id, $3 limit+1, $4 offset.
SELECT a.id::text AS id,
       a.project_id::text AS project_id,
       a.task_id::text AS task_id,
       a.revision::bigint AS revision,
       a.name AS name,
       a.size::bigint AS size,
       NULLIF(a.details->>'description', '') AS description,
       CASE WHEN a.created_at IS NOT NULL
            THEN to_char(a.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS added_at,
       NULLIF(a.details->>'unlinked_at', '') AS unlinked_at,
       p.archived AS project_archived,
       a.mode AS mode,
       a.availability AS availability,
       COALESCE(obj.removed, false) AS object_removed
FROM checklist.attachments a
JOIN checklist.projects p ON p.id = a.project_id
LEFT JOIN LATERAL (
    SELECT bool_or(
               o.state IN ('trash_pending', 'trashed', 'expired', 'missing', 'quarantined')
               OR EXISTS (
                   SELECT 1 FROM checklist.object_removal_intents i
                   WHERE i.object_id = o.id AND i.state = 'admitted'
               )
           ) AS removed
    FROM checklist.object_references r
    JOIN checklist.objects o ON o.id = r.object_id
    WHERE r.project_id = a.project_id AND r.ref_kind = 'attachment'
      AND r.ref_id = a.id AND r.representation = 'original'
) obj ON true
WHERE a.project_id = $1 AND a.task_id = $2 AND a.unlinked
ORDER BY a.created_at DESC NULLS LAST, a.id DESC
LIMIT $3 OFFSET $4
