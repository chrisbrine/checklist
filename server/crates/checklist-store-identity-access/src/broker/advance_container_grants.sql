-- Advance existing project grants with the session generation. A prior grant
-- edit still changes the generation gap and fences receipts from before it.
WITH advanced AS (
    UPDATE checklist.project_grants g SET generation=g.generation+1
    FROM checklist.session_projects sp
    WHERE g.issuer_id=$1 AND g.project_id<>$2 AND g.revoked_at IS NULL
      AND sp.session_id=g.issuer_id AND sp.project_id=g.project_id AND sp.status='active'
      AND sp.workspace_id IS NOT DISTINCT FROM g.workspace_id
    RETURNING g.project_id, g.generation - 1 AS old_generation, g.generation AS new_generation
)
UPDATE checklist.session_projects sp SET generation=s.authorization_generation
FROM checklist.sessions s, advanced
WHERE s.id=$1 AND sp.session_id=s.id AND sp.project_id=advanced.project_id
RETURNING advanced.project_id::text, advanced.old_generation::bigint, advanced.new_generation::bigint
