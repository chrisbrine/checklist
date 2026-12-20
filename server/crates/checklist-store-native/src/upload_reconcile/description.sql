-- The description an interrupted attachment_add carried, as its own publication sets it.
UPDATE checklist.attachments SET details = details || jsonb_build_object('description', COALESCE($3::text, ''))
WHERE project_id = $1 AND id = $2 AND mode = 'managed' AND availability = 'available'
