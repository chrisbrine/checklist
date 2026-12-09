-- The attested roles, and whether this worker session holds a full grant on
-- every own layer. Owner decision, 6 December 2026: a full worker session holds
-- every agent role and acts through its worker attestation. object_authority
-- then checks that every grant layer and the machine ceiling still allow it.
SELECT b.attestation->'roles',
    COALESCE(b.attestation->'roles' ? 'worker'
        AND COALESCE(b.owner_capabilities,b.attestation->'capabilities')='["full"]'::jsonb
        AND EXISTS(SELECT 1 FROM checklist.project_grants g
            JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=g.workspace_id
            WHERE g.issuer_id=b.session_id AND g.workspace_id=b.workspace_id AND g.revoked_at IS NULL
              AND g.capabilities='["full"]'::jsonb AND wc.capabilities='["full"]'::jsonb), false)
FROM checklist.identity_broker_sessions b WHERE b.session_id=$1
