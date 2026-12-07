CREATE TABLE checklist.owner_workspaces (
    project_id checklist.entity_id PRIMARY KEY REFERENCES checklist.projects ON DELETE CASCADE,
    revision checklist.revision_number NOT NULL,
    machine_id checklist.entity_id NOT NULL REFERENCES checklist.issuer_bindings,
    machine_generation checklist.revision_number NOT NULL,
    machine_grant_generation checklist.revision_number NOT NULL,
    incarnation uuid NOT NULL,
    authority_epoch checklist.revision_number NOT NULL,
    root_ref uuid NOT NULL,
    root_fingerprint checklist.sha256_digest NOT NULL,
    label text NOT NULL CHECK (octet_length(label) BETWEEN 1 AND 200),
    owner_proof_id uuid NOT NULL,
    FOREIGN KEY (owner_proof_id, project_id) REFERENCES checklist.owner_proofs(challenge_id, project_id)
);

CREATE TABLE checklist.owner_file_references (
    project_id checklist.entity_id NOT NULL,
    attachment_id checklist.entity_id NOT NULL,
    revision checklist.revision_number NOT NULL,
    workspace_revision checklist.revision_number NOT NULL,
    owner_proof_id uuid NOT NULL,
    local_ref uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('file','directory')),
    name text NOT NULL CHECK (octet_length(name) BETWEEN 1 AND 200),
    sha256 checklist.sha256_digest NOT NULL,
    size checklist.byte_count NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    request_id checklist.entity_id,
    form_revision checklist.revision_number,
    file_request_id checklist.entity_id,
    PRIMARY KEY (project_id, attachment_id, revision),
    FOREIGN KEY (project_id, attachment_id) REFERENCES checklist.attachments ON DELETE CASCADE,
    FOREIGN KEY (owner_proof_id, project_id) REFERENCES checklist.owner_proofs(challenge_id, project_id),
    CHECK ((request_id IS NULL) = (form_revision IS NULL)
       AND (request_id IS NULL) = (file_request_id IS NULL))
);
