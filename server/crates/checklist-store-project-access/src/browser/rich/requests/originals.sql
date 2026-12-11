CASE WHEN row->>'kind' = 'media' AND row->>'project_id' = ANY($6::text[]) THEN
    row || jsonb_build_object('originals', COALESCE((
        SELECT jsonb_agg(original ORDER BY original->>'reference_id')
        FROM (
            SELECT jsonb_build_object(
                'reference_id',o.id,'version',o.object_version::text,'sha256',encode(o.sha256,'hex'),
                'filename',left(o.display_name,512),'size',o.size::text
            ) AS original
            FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
            WHERE r.project_id=row->>'project_id' AND r.ref_id=row->>'target_id'
                AND r.ref_kind='media_item_target' AND r.representation='original' AND r.active
                AND o.project_id=r.project_id AND o.ticket_id IS NOT DISTINCT FROM r.ticket_id
                AND o.state='available' AND o.bucket_role='managed' AND o.kind='media'
                AND o.provider_version IS NULL
                AND NOT EXISTS (SELECT FROM checklist.tickets t WHERE t.project_id=o.project_id
                    AND t.id=o.ticket_id AND (t.trashed OR t.purged))
                AND NOT EXISTS (SELECT FROM checklist.object_removal_intents d
                    WHERE d.object_id=o.id AND d.state='admitted')
            ORDER BY o.id LIMIT 64
        ) visible_originals
    ),'[]'::jsonb))
ELSE row END
