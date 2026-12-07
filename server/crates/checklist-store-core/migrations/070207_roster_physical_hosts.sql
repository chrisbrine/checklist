CREATE TABLE checklist.roster_physical_hosts (
    computer_id uuid PRIMARY KEY CHECK (computer_id <> '00000000-0000-0000-0000-000000000000'),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 128),
    platform text NOT NULL CHECK (platform IN ('linux', 'macos'))
);

ALTER TABLE checklist.identity_machines ADD COLUMN physical_host_id uuid
    REFERENCES checklist.roster_physical_hosts(computer_id);
