CREATE TABLE checklist.roster_machine_host_history (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    issuer_id checklist.entity_id NOT NULL REFERENCES checklist.identity_machines(issuer_id),
    machine_generation checklist.revision_number NOT NULL,
    computer_id uuid NOT NULL REFERENCES checklist.roster_physical_hosts(computer_id),
    first_association boolean NOT NULL,
    previous_name text,
    name text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    CHECK (first_association OR (previous_name IS NOT NULL AND previous_name <> name))
);
