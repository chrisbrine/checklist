SELECT p.key_prefix, p.revision::bigint, p.policy_revision::bigint
FROM checklist.projects p WHERE p.id = $1::text
