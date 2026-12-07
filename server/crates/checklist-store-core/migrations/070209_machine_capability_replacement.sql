-- Owner capability replacement is distinct from the raw host attestation.
ALTER TABLE checklist.identity_machines ADD COLUMN owner_capabilities jsonb
    CHECK (owner_capabilities IS NULL OR jsonb_typeof(owner_capabilities) = 'array');
ALTER TABLE checklist.identity_broker_sessions ADD COLUMN owner_capabilities jsonb
    CHECK (owner_capabilities IS NULL OR jsonb_typeof(owner_capabilities) = 'array');

CREATE TABLE checklist.machine_capability_history (
    owner_proof_id uuid PRIMARY KEY REFERENCES checklist.owner_proofs(challenge_id),
    issuer_id checklist.entity_id NOT NULL REFERENCES checklist.identity_machines(issuer_id),
    previous_capabilities jsonb NOT NULL,
    capabilities jsonb NOT NULL CHECK (jsonb_typeof(capabilities) = 'array'),
    project_count bigint NOT NULL CHECK (project_count > 0),
    workspace_count bigint NOT NULL CHECK (workspace_count >= 0),
    session_count bigint NOT NULL CHECK (session_count >= 0),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
