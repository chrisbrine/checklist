SELECT EXISTS(
    SELECT 1 FROM checklist.integration_links
    WHERE project_id = ANY($1::text[]) AND removed_at IS NULL
)
