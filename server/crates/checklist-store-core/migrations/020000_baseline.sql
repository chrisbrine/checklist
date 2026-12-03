-- PostgreSQL 19. Apply in an empty database using the migration role.
CREATE SCHEMA checklist;
SET LOCAL search_path TO checklist, pg_catalog;

-- Legacy identifiers are byte-exact text. New entity identifiers normally render as UUIDs.
CREATE DOMAIN entity_id AS text COLLATE "C" CHECK (octet_length(VALUE) BETWEEN 1 AND 512);
CREATE DOMAIN revision_number AS bigint CHECK (VALUE > 0);
CREATE DOMAIN sha256_digest AS bytea CHECK (octet_length(VALUE) = 32);
CREATE DOMAIN small_json AS jsonb CHECK (octet_length(VALUE::text) <= 262144);
CREATE DOMAIN byte_count AS bigint CHECK (VALUE >= 0);

-- Source records.rowid is copied explicitly. Live inserts allocate under the record-order fence.
CREATE SEQUENCE record_storage_order AS bigint;

CREATE TABLE installation (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    server_id uuid NOT NULL UNIQUE,
    incarnation uuid NOT NULL UNIQUE,
    event_floor bigint NOT NULL DEFAULT 0,
    event_head bigint NOT NULL DEFAULT 0,
    event_window_epoch bigint NOT NULL DEFAULT 0 CHECK (event_window_epoch >= 0),
    authority_epoch revision_number NOT NULL DEFAULT 1,
    admission_mode text NOT NULL CHECK (admission_mode IN ('importing','read_only','writable','fenced')),
    CHECK (event_head >= event_floor AND event_floor >= 0)
);

-- Kept separate from the event allocator for preparation/publication lock order.
CREATE TABLE store_removal_fence (
    singleton boolean PRIMARY KEY DEFAULT true CHECK(singleton),
    epoch bigint NOT NULL DEFAULT 0 CHECK(epoch >= 0)
);
CREATE TABLE promotion_boundary (
    singleton boolean PRIMARY KEY DEFAULT true CHECK(singleton),
    source_snapshot_id sha256_digest NOT NULL,
    source_fence_id uuid NOT NULL,
    target_incarnation uuid NOT NULL,
    promoted_at timestamptz,
    semantic_write_seen boolean NOT NULL DEFAULT false,
    external_effect_admitted boolean NOT NULL DEFAULT false,
    CHECK (promoted_at IS NOT NULL OR NOT (semantic_write_seen OR external_effect_admitted))
);

CREATE TABLE issuer_bindings (
    id entity_id PRIMARY KEY,
    principal entity_id NOT NULL,
    kind text NOT NULL CHECK (kind IN ('owner_device','agent_session','machine')),
    generation revision_number NOT NULL,
    public_key bytea CHECK (octet_length(public_key) = 65),
    display_label text,
    created_at timestamptz NOT NULL,
    revoked_at timestamptz
);
CREATE INDEX issuer_principal_idx ON issuer_bindings (principal, kind);

CREATE TABLE issuer_keys (
    issuer_id entity_id NOT NULL REFERENCES issuer_bindings,
    generation revision_number NOT NULL,
    purpose text NOT NULL CHECK (purpose IN ('owner_signing','owner_transport','machine_attestation')),
    public_key bytea NOT NULL CHECK (octet_length(public_key) = 65),
    fingerprint sha256_digest NOT NULL,
    revoked_at timestamptz,
    PRIMARY KEY(issuer_id,generation,purpose)
);

CREATE TABLE auth_tokens (
    id uuid PRIMARY KEY,
    family_id uuid NOT NULL,
    issuer_id entity_id NOT NULL REFERENCES issuer_bindings,
    issuer_generation revision_number NOT NULL,
    audience text NOT NULL CHECK (audience IN ('owner','agent','machine','hook')),
    kind text NOT NULL CHECK (kind IN ('access','refresh')),
    verifier sha256_digest NOT NULL,
    verifier_version integer NOT NULL,
    expires_at timestamptz NOT NULL,
    absolute_expires_at timestamptz NOT NULL,
    used_at timestamptz,
    revoked_at timestamptz
);
CREATE INDEX auth_token_family_idx ON auth_tokens(family_id);
CREATE INDEX auth_token_expiry_idx ON auth_tokens(expires_at);

CREATE TABLE auth_challenges (
    id uuid PRIMARY KEY,
    issuer_id entity_id REFERENCES issuer_bindings,
    purpose text NOT NULL,
    binding_digest sha256_digest NOT NULL,
    enrollment_id uuid, enrollment_purpose text,
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 32),
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    CHECK ((purpose = 'machine_pair') =
           (enrollment_purpose IS NOT NULL AND enrollment_purpose IN ('machine_enroll','machine_key_rotation'))),
    CHECK ((enrollment_id IS NULL) = (enrollment_purpose IS NULL))
);
CREATE INDEX auth_challenge_expiry_idx ON auth_challenges(expires_at);

CREATE TABLE auth_enrollments (
    id uuid PRIMARY KEY,
    purpose text NOT NULL,
    verifier sha256_digest NOT NULL,
    verifier_version integer NOT NULL,
    authorized_scope small_json NOT NULL,
    target_key_fingerprint sha256_digest NOT NULL,
    target_key_purpose text NOT NULL CHECK(target_key_purpose IN
        ('owner_signing','owner_transport','machine_attestation')),
    approval_binding sha256_digest NOT NULL,
    authority_epoch revision_number NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    UNIQUE(id,purpose),
    CHECK ((purpose IN ('first_owner','additional_owner','owner_recovery','owner_key_rotation')
            AND target_key_purpose IN ('owner_signing','owner_transport'))
        OR (purpose IN ('machine_enroll','machine_key_rotation') AND target_key_purpose = 'machine_attestation'))
);
CREATE INDEX auth_enrollment_expiry_idx ON auth_enrollments(expires_at);
ALTER TABLE auth_challenges ADD FOREIGN KEY(enrollment_id,enrollment_purpose)
    REFERENCES auth_enrollments(id,purpose) MATCH FULL;

CREATE TABLE payloads (
    id uuid PRIMARY KEY, bytes byte_count NOT NULL CHECK(bytes <= 16777216), sha256 sha256_digest NOT NULL,
    part_count integer NOT NULL CHECK(part_count BETWEEN 0 AND 64),
    CHECK ((bytes = 0 AND part_count = 0) OR (bytes > 0 AND part_count BETWEEN 1 AND bytes
            AND bytes <= part_count::bigint * 262144))
);
CREATE TABLE payload_parts (
    payload_id uuid NOT NULL REFERENCES payloads ON DELETE CASCADE,
    ordinal integer NOT NULL CHECK(ordinal >= 0), data bytea NOT NULL CHECK(octet_length(data) <= 262144),
    PRIMARY KEY(payload_id,ordinal),
    CHECK(ordinal < 64 AND octet_length(data) > 0)
);

CREATE TABLE projects (
    id entity_id PRIMARY KEY,
    revision revision_number NOT NULL,
    storage_order bigint NOT NULL UNIQUE DEFAULT nextval('record_storage_order'),
    name text NOT NULL,
    key_prefix text NOT NULL,
    archived boolean NOT NULL DEFAULT false,
    agent_rule_changes text NOT NULL CHECK (agent_rule_changes IN ('allowed','owner_only')),
    policy_revision revision_number NOT NULL,
    taxonomy_revision revision_number NOT NULL,
    settings_revision revision_number NOT NULL,
    context_revision revision_number NOT NULL,
    closed_days integer NOT NULL CHECK (closed_days BETWEEN 1 AND 36500),
    closed_purge_enabled boolean NOT NULL DEFAULT true,
    done_evidence_enabled boolean NOT NULL DEFAULT true,
    next_ticket_number bigint NOT NULL,
    next_epic_number bigint NOT NULL,
    next_triage_number bigint NOT NULL,
    created_at timestamptz,
    updated_at timestamptz,
    details small_json NOT NULL DEFAULT '{}'::jsonb
);
CREATE TABLE project_removal_fences (
    project_id entity_id PRIMARY KEY REFERENCES projects,
    epoch bigint NOT NULL DEFAULT 0 CHECK(epoch >= 0)
);
CREATE TABLE project_work_fences (
    project_id entity_id PRIMARY KEY REFERENCES projects
);

CREATE TABLE workspace_grants (
    id entity_id PRIMARY KEY,
    project_id entity_id NOT NULL REFERENCES projects,
    machine_id entity_id NOT NULL REFERENCES issuer_bindings,
    revision revision_number NOT NULL,
    root_ref entity_id NOT NULL,
    root_fingerprint sha256_digest NOT NULL,
    binding_scope entity_id NOT NULL,
    permission text NOT NULL CHECK (permission IN ('read','write')),
    revoked_at timestamptz
);
CREATE UNIQUE INDEX workspace_grants_live_root_idx
    ON workspace_grants(machine_id, root_ref) WHERE revoked_at IS NULL;

CREATE TABLE project_grants (
    project_id entity_id NOT NULL REFERENCES projects,
    issuer_id entity_id NOT NULL REFERENCES issuer_bindings,
    generation revision_number NOT NULL,
    workspace_id entity_id REFERENCES workspace_grants,
    capabilities small_json NOT NULL,
    revoked_at timestamptz,
    PRIMARY KEY(project_id, issuer_id)
);
CREATE INDEX project_grants_issuer_idx ON project_grants(issuer_id, project_id);

CREATE TABLE sessions (
    id entity_id PRIMARY KEY,
    revision revision_number NOT NULL,
    principal entity_id,
    machine_id entity_id REFERENCES issuer_bindings,
    parent_session_id entity_id REFERENCES sessions DEFERRABLE INITIALLY DEFERRED,
    provider text NOT NULL,
    native_installation entity_id,
    native_conversation_id entity_id,
    native_subagent_id entity_id,
    authorization_generation revision_number NOT NULL,
    state text NOT NULL,
    last_seen timestamptz,
    ended_at timestamptz,
    details small_json NOT NULL DEFAULT '{}'::jsonb
);
CREATE UNIQUE INDEX session_native_idx ON sessions
    (machine_id,provider,native_installation,native_conversation_id,native_subagent_id)
    NULLS NOT DISTINCT WHERE machine_id IS NOT NULL AND native_conversation_id IS NOT NULL;

-- A verified rebind changes the host association but preserves one canonical session.
CREATE TABLE native_conversations (
    issuer_lineage_id entity_id NOT NULL, provider text NOT NULL,
    native_conversation_id entity_id NOT NULL, native_subagent_id entity_id,
    session_id entity_id NOT NULL UNIQUE REFERENCES sessions,
    UNIQUE NULLS NOT DISTINCT(issuer_lineage_id,provider,native_conversation_id,native_subagent_id)
);

CREATE TABLE session_projects (
    project_id entity_id NOT NULL REFERENCES projects,
    session_id entity_id NOT NULL REFERENCES sessions,
    workspace_id entity_id REFERENCES workspace_grants,
    generation revision_number NOT NULL,
    status text NOT NULL,
    inbox_ordinal integer NOT NULL CHECK(inbox_ordinal >= 0),
    PRIMARY KEY(project_id,session_id), UNIQUE(session_id,inbox_ordinal)
);
CREATE INDEX session_projects_session_idx ON session_projects(session_id,project_id);

CREATE TABLE statuses (
    project_id entity_id NOT NULL REFERENCES projects,
    id entity_id NOT NULL, revision revision_number NOT NULL,
    storage_order bigint NOT NULL UNIQUE DEFAULT nextval('record_storage_order'),
    name text NOT NULL, category text NOT NULL, color text, sort_order bigint NOT NULL,
    retired boolean NOT NULL DEFAULT false, updated_at timestamptz,
    PRIMARY KEY(project_id,id)
);
CREATE INDEX statuses_order_idx ON statuses(project_id,retired,sort_order,id);
CREATE TABLE tags (
    project_id entity_id NOT NULL REFERENCES projects,
    id entity_id NOT NULL, revision revision_number NOT NULL,
    storage_order bigint NOT NULL UNIQUE DEFAULT nextval('record_storage_order'),
    name text NOT NULL, color text, sort_order bigint NOT NULL, retired boolean NOT NULL DEFAULT false,
    PRIMARY KEY(project_id,id)
);
CREATE INDEX tags_order_idx ON tags(project_id,retired,sort_order,id);

CREATE TABLE epics (
    project_id entity_id NOT NULL REFERENCES projects,
    id entity_id NOT NULL, key text COLLATE "C" NOT NULL, revision revision_number NOT NULL,
    storage_order bigint NOT NULL UNIQUE DEFAULT nextval('record_storage_order'),
    name text NOT NULL, archived boolean NOT NULL DEFAULT false,
    created_at timestamptz, updated_at timestamptz,
    details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id), UNIQUE(project_id,key)
);
CREATE TABLE epic_reference_fence (
    singleton boolean PRIMARY KEY DEFAULT true CHECK(singleton),
    index_ready boolean NOT NULL
);
CREATE TABLE retired_epic_targets (
    target entity_id PRIMARY KEY
);
CREATE TABLE epic_incoming_refs (
    source_kind text NOT NULL CHECK(source_kind IN ('record','event')),
    source_id entity_id NOT NULL, source_project_id entity_id REFERENCES projects,
    target entity_id NOT NULL,
    UNIQUE NULLS NOT DISTINCT(source_project_id,source_kind,source_id,target)
);
CREATE INDEX epic_incoming_target_idx ON epic_incoming_refs(target,source_kind,source_id);
CREATE TABLE epic_unproven_sources (
    source_kind text NOT NULL CHECK(source_kind IN ('record','event')),
    source_id entity_id NOT NULL, source_project_id entity_id REFERENCES projects,
    reason text NOT NULL CHECK(reason IN ('invalid_payload','payload_too_large')),
    UNIQUE NULLS NOT DISTINCT(source_project_id,source_kind,source_id)
);

CREATE TABLE triages (
    project_id entity_id NOT NULL REFERENCES projects,
    id entity_id NOT NULL, key text COLLATE "C" NOT NULL, revision revision_number NOT NULL,
    storage_order bigint NOT NULL UNIQUE DEFAULT nextval('record_storage_order'),
    name text NOT NULL, archived boolean NOT NULL DEFAULT false,
    created_at timestamptz, updated_at timestamptz,
    details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id), UNIQUE(project_id,key)
);

CREATE TABLE tickets (
    project_id entity_id NOT NULL REFERENCES projects,
    id entity_id NOT NULL, key text COLLATE "C" NOT NULL, revision revision_number NOT NULL,
    epic_id entity_id, status_id entity_id, active_attempt_id entity_id, current_manifest_id entity_id,
    title text NOT NULL, brief text, kind text, readiness text,
    priority text, sort_order bigint,
    storage_order bigint NOT NULL UNIQUE DEFAULT nextval('record_storage_order'),
    assigned_session_id entity_id REFERENCES sessions, assigned_owner boolean NOT NULL DEFAULT false,
    archived boolean NOT NULL DEFAULT false, trashed boolean NOT NULL DEFAULT false,
    purged boolean NOT NULL DEFAULT false, created_at timestamptz, updated_at timestamptz,
    closed_at timestamptz, close_activity_at timestamptz, purged_at timestamptz,
    health_due_at timestamptz,
    details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id), UNIQUE(project_id,key),
    FOREIGN KEY(project_id,epic_id) REFERENCES epics DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(project_id,status_id) REFERENCES statuses DEFERRABLE INITIALLY DEFERRED,
    CHECK (purged OR (epic_id IS NOT NULL AND status_id IS NOT NULL AND readiness IS NOT NULL)),
    CHECK (NOT (assigned_owner AND assigned_session_id IS NOT NULL))
);
CREATE INDEX tickets_worker_order_idx ON tickets(project_id,archived,storage_order) WHERE NOT purged AND NOT trashed;
CREATE INDEX tickets_status_idx ON tickets(project_id,status_id,sort_order,id) WHERE NOT purged;
CREATE INDEX tickets_epic_idx ON tickets(project_id,epic_id,sort_order,id) WHERE NOT purged;
-- Candidate grams are optional. Always verify the original locale-aware predicate.
CREATE TABLE ticket_search_grams (
    project_id entity_id NOT NULL REFERENCES projects, profile_id entity_id NOT NULL,
    source_kind text NOT NULL CHECK(source_kind IN ('worker_ticket','owner_ticket','owner_triage')),
    source_id entity_id NOT NULL, gram text COLLATE "C" NOT NULL CHECK(char_length(gram) = 3),
    PRIMARY KEY(project_id,profile_id,source_kind,gram,source_id)
);
CREATE INDEX ticket_search_grams_source_idx ON ticket_search_grams(project_id,source_kind,source_id);
CREATE INDEX tickets_health_idx ON tickets(health_due_at,project_id,id) WHERE health_due_at IS NOT NULL;
CREATE INDEX tickets_planned_idx ON tickets(project_id,assigned_session_id,assigned_owner,id) WHERE NOT purged;
CREATE INDEX tickets_closed_idx ON tickets(project_id,close_activity_at,id) WHERE closed_at IS NOT NULL AND NOT purged;

CREATE TABLE ticket_tags (
    project_id entity_id NOT NULL, ticket_id entity_id NOT NULL, tag_id entity_id NOT NULL,
    PRIMARY KEY(project_id,ticket_id,tag_id),
    FOREIGN KEY(project_id,ticket_id) REFERENCES tickets ON DELETE CASCADE,
    FOREIGN KEY(project_id,tag_id) REFERENCES tags
);
CREATE INDEX ticket_tags_filter_idx ON ticket_tags(project_id,tag_id,ticket_id);

CREATE TABLE triage_memberships (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    triage_id entity_id NOT NULL, task_id entity_id NOT NULL,
    joined_at timestamptz NOT NULL, exited_at timestamptz, exit_id entity_id,
    exit_reason text, actor entity_id, details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id),
    FOREIGN KEY(project_id,triage_id) REFERENCES triages,
    FOREIGN KEY(project_id,task_id) REFERENCES tickets,
    CHECK (exited_at IS NULL OR exited_at >= joined_at)
);
CREATE UNIQUE INDEX triage_one_open_ticket_idx ON triage_memberships(project_id,task_id) WHERE exited_at IS NULL;
CREATE INDEX triage_current_members_idx ON triage_memberships(project_id,triage_id,task_id) WHERE exited_at IS NULL;

CREATE TABLE triage_orchestrations (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    triage_id entity_id NOT NULL, session_id entity_id NOT NULL REFERENCES sessions,
    authorization_generation revision_number NOT NULL, state text NOT NULL,
    started_at timestamptz, ended_at timestamptz, prior_id entity_id,
    details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id), FOREIGN KEY(project_id,triage_id) REFERENCES triages
);
CREATE UNIQUE INDEX triage_one_current_orchestrator_idx
    ON triage_orchestrations(project_id,triage_id) WHERE ended_at IS NULL;
CREATE UNIQUE INDEX session_one_current_triage_idx
    ON triage_orchestrations(project_id,session_id) WHERE ended_at IS NULL;

CREATE TABLE relations (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    source_task_id entity_id NOT NULL, target_task_id entity_id NOT NULL,
    relation text NOT NULL, required boolean, state text NOT NULL, created_at timestamptz,
    details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id),
    FOREIGN KEY(project_id,source_task_id) REFERENCES tickets,
    -- Unresolved historical targets keep the original ID without a live FK.
    CHECK(source_task_id <> target_task_id)
);
CREATE UNIQUE INDEX relations_current_idx
    ON relations(project_id,source_task_id,relation,target_task_id) WHERE state = 'active';
CREATE INDEX relations_target_idx ON relations(project_id,target_task_id,relation,state);

CREATE TABLE attempts (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    task_id entity_id NOT NULL, session_id entity_id, principal entity_id,
    phase text NOT NULL, state text NOT NULL, authorization_generation revision_number,
    token_verifier sha256_digest, token_epoch bigint NOT NULL DEFAULT 0,
    parent_attempt_id entity_id, review_request_id entity_id, manifest_id entity_id, gate text, return_triage_id entity_id,
    policy_revision revision_number, started_at timestamptz, ended_at timestamptz,
    health_progress_at timestamptz,
    details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id), UNIQUE(project_id,task_id,id),
    UNIQUE NULLS NOT DISTINCT(project_id,id,parent_attempt_id),
    FOREIGN KEY(project_id,task_id) REFERENCES tickets,
    FOREIGN KEY(project_id,task_id,parent_attempt_id) REFERENCES attempts(project_id,task_id,id)
        DEFERRABLE INITIALLY DEFERRED,
    CHECK (parent_attempt_id IS DISTINCT FROM id),
    CHECK (review_request_id IS NULL OR (gate IS NOT NULL AND manifest_id IS NOT NULL))
);
CREATE UNIQUE INDEX one_live_top_attempt_idx ON attempts(project_id,task_id)
    WHERE parent_attempt_id IS NULL AND state = 'active';
CREATE INDEX attempts_session_idx ON attempts(session_id,authorization_generation,state);
CREATE INDEX attempts_ticket_idx ON attempts(project_id,task_id,started_at,id);

