SET LOCAL search_path TO checklist, pg_catalog;

CREATE TABLE identity_owner_state (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    principal entity_id NOT NULL,
    recovery_public_key bytea NOT NULL CHECK (octet_length(recovery_public_key) = 65),
    initialized boolean NOT NULL DEFAULT false
);

CREATE TABLE identity_owner_recoveries (
    challenge_id uuid PRIMARY KEY REFERENCES auth_challenges,
    previous_epoch revision_number NOT NULL,
    replacement_id entity_id NOT NULL REFERENCES issuer_bindings,
    replacement_fingerprint sha256_digest NOT NULL,
    signature bytea NOT NULL CHECK (octet_length(signature) = 64),
    signed_envelope small_json NOT NULL,
    recovered_at timestamptz NOT NULL
);

-- Wire-proof inputs are stamped when issuing the challenge. Preserve them
-- across configuration changes and retain the audit rows after consumption.
CREATE TABLE identity_challenge_bindings (
    challenge_id uuid PRIMARY KEY REFERENCES auth_challenges ON DELETE CASCADE,
    incarnation uuid NOT NULL,
    authority_epoch revision_number NOT NULL,
    origin text NOT NULL,
    issuer_generation revision_number NOT NULL,
    method text NOT NULL,
    project_id entity_id,
    command_id uuid,
    grant_generation revision_number,
    CHECK ((project_id IS NULL) = (grant_generation IS NULL))
);

CREATE TABLE identity_token_families (
    id uuid PRIMARY KEY,
    issuer_id entity_id NOT NULL REFERENCES issuer_bindings,
    incarnation uuid NOT NULL,
    authority_epoch revision_number NOT NULL,
    revoked_at timestamptz
);
CREATE INDEX identity_token_families_issuer_idx ON identity_token_families(issuer_id);

CREATE TABLE identity_machines (
    issuer_id entity_id PRIMARY KEY REFERENCES issuer_bindings,
    providers small_json NOT NULL
);

CREATE TABLE identity_broker_sessions (
    session_id entity_id PRIMARY KEY REFERENCES sessions,
    machine_generation revision_number NOT NULL,
    workspace_id entity_id NOT NULL REFERENCES workspace_grants,
    workspace_revision revision_number NOT NULL,
    machine_grant_generation revision_number NOT NULL,
    attestation small_json NOT NULL
);
CREATE INDEX identity_broker_sessions_workspace_idx ON identity_broker_sessions(workspace_id);

-- Historical rows may still contain the same native conversation across
-- provider installations. New live identities use the exact framed lineage
-- and provider installation in the canonical conversation key.
CREATE INDEX owner_proofs_command_idx ON owner_proofs(principal,command_id);

CREATE TABLE identity_workspace_capabilities (
    workspace_id entity_id PRIMARY KEY REFERENCES workspace_grants,
    capabilities small_json NOT NULL
);

CREATE INDEX identity_native_lookup_idx
    ON native_conversations(provider,native_conversation_id,native_subagent_id);
