CREATE TABLE checklist.roster_host_history (
    owner_proof_id uuid PRIMARY KEY REFERENCES checklist.owner_proofs(challenge_id),
    issuer_id checklist.entity_id REFERENCES checklist.identity_machines(issuer_id),
    computer_id uuid NOT NULL REFERENCES checklist.roster_physical_hosts(computer_id),
    previous_computer_id uuid REFERENCES checklist.roster_physical_hosts(computer_id),
    previous_name text,
    name text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    CHECK (issuer_id IS NOT NULL OR (previous_computer_id IS NULL AND previous_name IS NOT NULL))
);
