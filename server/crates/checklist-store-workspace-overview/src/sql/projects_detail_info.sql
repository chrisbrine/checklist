-- Opt-in `GET /v1/projects/{p}?view=info` raw facts (audience filtering happens in Rust).
-- $1 project_id (text).
SELECT
    jsonb_build_object(
        'id', p.id, 'selector', 'p1_' || encode(convert_to(p.id, 'UTF8'), 'hex'),
        'revision', p.revision::text, 'name', p.name, 'archived', p.archived,
        'brief', COALESCE(p.details->>'brief', ''),
        'pinned_decisions', COALESCE((SELECT jsonb_agg(jsonb_build_object('id', pin->>'id', 'text', pin->>'body'))
            FROM jsonb_array_elements(CASE WHEN jsonb_typeof(p.details->'pinned_decisions') = 'array'
                THEN p.details->'pinned_decisions' ELSE '[]'::jsonb END) pin
            WHERE pin->>'id' IS NOT NULL AND pin->>'body' IS NOT NULL), '[]'::jsonb),
        'icon', (SELECT jsonb_build_object('object_id', o.id, 'version', o.object_version::text,
                    'sha256', encode(o.sha256, 'hex'))
            FROM checklist.object_references r JOIN checklist.objects o ON o.id = r.object_id
            WHERE r.project_id = p.id AND r.ref_kind = 'project' AND r.ref_id = p.id
              AND r.representation = 'icon' AND r.active
              AND o.project_id = p.id AND o.state = 'available'
            ORDER BY o.object_version DESC, o.id LIMIT 1)
    ) AS base,
    p.key_prefix::text AS key_prefix,
    nullif(btrim(COALESCE(p.details->>'icon', p.details->'icon_asset'->>'fallback_symbol')), '') AS symbol,
    nullif(btrim(p.details->>'origin'), '') AS origin,
    COALESCE(CASE WHEN jsonb_typeof(p.details->'policy') = 'object' THEN p.details->'policy' END, '{}'::jsonb) AS policy,
    p.closed_days AS closed_days,
    p.closed_purge_enabled AS closed_purge_enabled,
    p.done_evidence_enabled AS done_evidence_enabled,
    CASE WHEN jsonb_typeof(p.details->'archive_storage') = 'object' THEN p.details->'archive_storage' END AS archive_storage
FROM checklist.projects p
WHERE p.id = $1
