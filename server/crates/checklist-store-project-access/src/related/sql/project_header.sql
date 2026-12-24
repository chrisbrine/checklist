SELECT p.key_prefix,
       COALESCE((p.details->>'decisions_revision')::bigint, p.context_revision::bigint) AS decisions_revision,
       COALESCE(p.details->'pinned_decisions', '[]'::jsonb) AS pinned_decisions
FROM checklist.projects p
WHERE p.id = $1::text
