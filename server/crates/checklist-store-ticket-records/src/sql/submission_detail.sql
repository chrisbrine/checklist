-- Single submission (manifest) detail header and stored evidence JSON (CL-921 / CL-864 T8).
-- $1 project_id, $2 task_id, $3 manifest_id, $4 can_read_agents.
SELECT m.id::text AS id,
       m.project_id::text AS project_id,
       m.task_id::text AS task_id,
       (t.current_manifest_id IS NOT NULL AND t.current_manifest_id = m.id) AS is_current,
       CASE WHEN m.details->'evidence'->>'kind' = 'decision' THEN 'decision' ELSE 'files' END AS kind,
       CASE WHEN $4 THEN NULLIF(COALESCE(
           NULLIF(m.details->>'author_display', ''),
           NULLIF(s.details->>'label', ''),
           CASE WHEN m.details->>'author_principal' IN ('owner', 'human') THEN 'Owner'
                WHEN m.details->>'author_principal' = 'system' THEN 'Checklist'
                ELSE COALESCE(ib.label, NULLIF(m.details->>'author_principal', '')) END
       ), '') END AS author,
       to_char(m.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS created_at,
       CASE WHEN jsonb_typeof(m.details->'evidence'->'artifact_refs') = 'array'
            THEN jsonb_array_length(m.details->'evidence'->'artifact_refs')::bigint ELSE 0 END AS file_count,
       CASE WHEN jsonb_typeof(m.details->'evidence'->'checks') = 'array'
            THEN jsonb_array_length(m.details->'evidence'->'checks')::bigint ELSE 0 END AS check_count,
       COALESCE(jsonb_typeof(m.details->'evidence'->'playtest_bundle') = 'object', false) AS has_playtest,
       m.revision::bigint AS revision,
       encode(m.digest, 'hex') AS digest_hex,
       m.acceptance_revision::bigint AS acceptance_revision,
       m.policy_revision::bigint AS policy_revision,
       COALESCE(m.details->'evidence', '{}'::jsonb) AS evidence,
       COALESCE(m.details->'inspection_snapshots', '[]'::jsonb) AS inspection_snapshots
FROM checklist.manifests m
JOIN checklist.tickets t ON (t.project_id, t.id) = (m.project_id, m.task_id)
LEFT JOIN checklist.sessions s ON s.id = m.details->>'author_session_id'
LEFT JOIN LATERAL (
    SELECT NULLIF(i.display_label, '') AS label
    FROM checklist.issuer_bindings i
    WHERE $4 AND m.details->>'author_principal' IS NOT NULL
      AND i.principal = m.details->>'author_principal'
    ORDER BY i.created_at DESC, i.id
    LIMIT 1
) ib ON true
WHERE m.project_id = $1 AND m.task_id = $2 AND m.id = $3
