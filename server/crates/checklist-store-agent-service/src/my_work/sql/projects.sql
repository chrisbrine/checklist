SELECT id::text, key_prefix, name, policy_revision::bigint
FROM checklist.projects
WHERE id = ANY($1::text[]) AND NOT archived
ORDER BY name, id
