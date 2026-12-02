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

CREATE TABLE reservation_storage (
    id entity_id PRIMARY KEY
);
CREATE TABLE historical_file_scopes (
    project_id entity_id NOT NULL, attempt_id entity_id NOT NULL,
    ordinal integer NOT NULL CHECK(ordinal >= 0),
    canonical_path text COLLATE "C" NOT NULL CHECK(canonical_path LIKE '/%'),
    declared_path text COLLATE "C" NOT NULL CHECK(declared_path LIKE '/%'),
    permission text NOT NULL CHECK(permission IN ('read','write')),
    PRIMARY KEY(project_id,attempt_id,ordinal),
    FOREIGN KEY(project_id,attempt_id) REFERENCES attempts
);
CREATE TABLE reservations (
    project_id entity_id NOT NULL, attempt_id entity_id NOT NULL,
    ordinal integer NOT NULL CHECK(ordinal >= 0),
    scope_kind text NOT NULL, permission text NOT NULL,
    workspace_id entity_id REFERENCES workspace_grants, released_at timestamptz,
    storage_id entity_id REFERENCES reservation_storage,
    canonical_path text COLLATE "C", declared_path text COLLATE "C",
    path_digest sha256_digest, lane_id text COLLATE "C", units integer,
    parent_attempt_id entity_id,
    PRIMARY KEY(project_id,attempt_id,ordinal),
    UNIQUE(project_id,attempt_id,ordinal,storage_id),
    FOREIGN KEY(project_id,attempt_id) REFERENCES attempts,
    FOREIGN KEY(project_id,attempt_id,parent_attempt_id)
        REFERENCES attempts(project_id,id,parent_attempt_id),
    CHECK ((scope_kind = 'file' AND permission IN ('read','write')
            AND storage_id IS NOT NULL AND path_digest IS NOT NULL
            AND canonical_path IS NOT NULL AND canonical_path LIKE '/%'
            AND declared_path IS NOT NULL AND declared_path LIKE '/%'
            AND lane_id IS NULL AND units IS NULL AND parent_attempt_id IS NULL)
        OR (scope_kind = 'lane' AND permission = 'reserve' AND storage_id IS NULL
            AND canonical_path IS NULL AND declared_path IS NULL AND path_digest IS NULL
            AND lane_id IS NOT NULL AND lane_id ~ '^[A-Za-z0-9_.-]{1,100}$'
            AND units IS NOT NULL AND units BETWEEN 1 AND 32))
);
CREATE INDEX reservations_live_path_idx ON reservations(storage_id,path_digest)
    WHERE released_at IS NULL AND scope_kind = 'file' AND permission = 'write';
CREATE INDEX reservations_live_lane_idx ON reservations(project_id,lane_id,parent_attempt_id)
    WHERE released_at IS NULL AND scope_kind = 'lane';
CREATE TABLE reservation_path_prefixes (
    storage_id entity_id NOT NULL, prefix_digest sha256_digest NOT NULL,
    project_id entity_id NOT NULL, attempt_id entity_id NOT NULL, ordinal integer NOT NULL,
    PRIMARY KEY(storage_id,prefix_digest,project_id,attempt_id,ordinal),
    FOREIGN KEY(project_id,attempt_id,ordinal,storage_id)
        REFERENCES reservations(project_id,attempt_id,ordinal,storage_id) ON DELETE CASCADE
);

CREATE TABLE manifests (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    task_id entity_id NOT NULL, attempt_id entity_id,
    digest sha256_digest NOT NULL, acceptance_revision revision_number NOT NULL,
    policy_revision revision_number, created_at timestamptz NOT NULL,
    details small_json NOT NULL DEFAULT '{}'::jsonb, payload_id uuid REFERENCES payloads,
    PRIMARY KEY(project_id,id), UNIQUE(project_id,task_id,id),
    FOREIGN KEY(project_id,task_id) REFERENCES tickets,
    FOREIGN KEY(project_id,task_id,attempt_id) REFERENCES attempts(project_id,task_id,id)
        DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX manifests_ticket_idx ON manifests(project_id,task_id,created_at,id);
CREATE TABLE manifest_contributors (
    project_id entity_id NOT NULL, manifest_id entity_id NOT NULL, ordinal integer NOT NULL,
    principal entity_id, session_id entity_id, execution_domain entity_id,
    snapshot small_json NOT NULL,
    PRIMARY KEY(project_id,manifest_id,ordinal),
    FOREIGN KEY(project_id,manifest_id) REFERENCES manifests
);

CREATE TABLE review_requests (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    task_id entity_id NOT NULL, manifest_id entity_id NOT NULL, gate text NOT NULL, state text NOT NULL,
    prior_request_id entity_id, created_at timestamptz NOT NULL, closed_at timestamptz,
    details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id),
    UNIQUE(project_id,task_id,id), UNIQUE(project_id,task_id,id,manifest_id,gate),
    FOREIGN KEY(project_id,task_id) REFERENCES tickets,
    FOREIGN KEY(project_id,task_id,manifest_id) REFERENCES manifests(project_id,task_id,id),
    FOREIGN KEY(project_id,task_id,prior_request_id) REFERENCES review_requests(project_id,task_id,id)
        DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX review_pending_idx ON review_requests(project_id,task_id,state,gate,created_at,id);
CREATE TABLE reviews (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    task_id entity_id NOT NULL, review_request_id entity_id NOT NULL, manifest_id entity_id NOT NULL,
    actor entity_id NOT NULL, gate text NOT NULL, verdict text NOT NULL, created_at timestamptz NOT NULL,
    supersedes_verdict_id entity_id, details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id), UNIQUE(project_id,task_id,id,gate),
    FOREIGN KEY(project_id,task_id,review_request_id,manifest_id,gate)
        REFERENCES review_requests(project_id,task_id,id,manifest_id,gate),
    FOREIGN KEY(project_id,task_id,supersedes_verdict_id,gate) REFERENCES reviews(project_id,task_id,id,gate)
        DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX reviews_request_idx ON reviews(project_id,review_request_id,created_at,id);
ALTER TABLE attempts ADD FOREIGN KEY(project_id,task_id,review_request_id,manifest_id,gate)
    REFERENCES review_requests(project_id,task_id,id,manifest_id,gate) DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE attempts ADD FOREIGN KEY(project_id,task_id,manifest_id)
    REFERENCES manifests(project_id,task_id,id) DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE tickets ADD FOREIGN KEY(project_id,id,active_attempt_id)
    REFERENCES attempts(project_id,task_id,id) DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE tickets ADD FOREIGN KEY(project_id,id,current_manifest_id)
    REFERENCES manifests(project_id,task_id,id) DEFERRABLE INITIALLY DEFERRED;

CREATE TABLE findings (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    task_id entity_id NOT NULL, gate text NOT NULL, severity text NOT NULL, state text NOT NULL,
    first_review_id entity_id, latest_resolution_id entity_id, created_at timestamptz NOT NULL,
    details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id), FOREIGN KEY(project_id,task_id) REFERENCES tickets
);
CREATE INDEX findings_ticket_idx ON findings(project_id,task_id,state,severity,id);

CREATE TABLE human_requests (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    storage_order bigint NOT NULL UNIQUE DEFAULT nextval('record_storage_order'),
    task_id entity_id, requester_kind text NOT NULL CHECK(requester_kind IN ('worker','owner','system','historical')),
    requester_label entity_id NOT NULL, requester_session_id entity_id REFERENCES sessions,
    requester_generation revision_number, form_revision revision_number NOT NULL,
    target_attachment_id entity_id, target_manifest_id entity_id, target_digest sha256_digest,
    blocking boolean NOT NULL, state text NOT NULL, owner_snoozed boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL, updated_at timestamptz, form small_json NOT NULL,
    details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id), FOREIGN KEY(project_id,task_id) REFERENCES tickets,
    CHECK ((requester_kind = 'worker') = (requester_session_id IS NOT NULL)),
    CHECK (requester_session_id IS NOT NULL OR requester_generation IS NULL)
);
CREATE INDEX human_request_attention_idx ON human_requests(project_id,state,owner_snoozed,created_at,id);
CREATE INDEX human_request_overview_idx ON human_requests(project_id,storage_order)
    WHERE state NOT IN ('answered','canceled','cancelled','superseded','resolved');

CREATE TABLE owner_proofs (
    challenge_id uuid PRIMARY KEY, device_id entity_id NOT NULL REFERENCES issuer_bindings,
    device_generation revision_number NOT NULL, principal entity_id NOT NULL,
    command_id uuid NOT NULL, action text NOT NULL, project_id entity_id REFERENCES projects,
    incarnation uuid NOT NULL,
    payload_digest sha256_digest NOT NULL, key_fingerprint sha256_digest NOT NULL,
    signature bytea NOT NULL CHECK (octet_length(signature) = 64),
    signed_envelope small_json NOT NULL, admitted_at timestamptz NOT NULL,
    UNIQUE(challenge_id,incarnation,action), UNIQUE(challenge_id,project_id)
);
CREATE TABLE direction_dispositions (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    task_id entity_id NOT NULL, direction_id entity_id NOT NULL, attempt_id entity_id,
    disposition text NOT NULL CHECK(disposition IN ('addressed','waived')),
    actor entity_id NOT NULL, created_at timestamptz NOT NULL, details small_json NOT NULL,
    PRIMARY KEY(project_id,id),
    FOREIGN KEY(project_id,task_id) REFERENCES tickets,
    FOREIGN KEY(project_id,task_id,attempt_id) REFERENCES attempts(project_id,task_id,id)
);
CREATE INDEX direction_dispositions_target_idx ON direction_dispositions(project_id,task_id,direction_id);

CREATE TABLE request_responses (
    project_id entity_id NOT NULL, id entity_id NOT NULL, request_id entity_id NOT NULL,
    revision revision_number NOT NULL, form_revision revision_number NOT NULL,
    origin text NOT NULL CHECK (origin IN ('owner_verified','legacy_human','legacy_other')),
    proof_id uuid REFERENCES owner_proofs, created_at timestamptz NOT NULL, payload small_json NOT NULL,
    PRIMARY KEY(project_id,id), UNIQUE(project_id,request_id,id),
    UNIQUE(project_id,request_id,id,proof_id),
    FOREIGN KEY(project_id,request_id) REFERENCES human_requests,
    FOREIGN KEY(proof_id,project_id) REFERENCES owner_proofs(challenge_id,project_id),
    CHECK ((origin = 'owner_verified') = (proof_id IS NOT NULL))
);
CREATE INDEX request_responses_request_idx ON request_responses(project_id,request_id,created_at,id);

-- Historical imported answers and confirmations never occupy this authority table.
CREATE TABLE backup_retention_confirmations (
    id uuid PRIMARY KEY, incarnation uuid NOT NULL,
    source text NOT NULL CHECK(source IN ('owner_answer','owner_settings')),
    project_id entity_id, request_id entity_id, response_id entity_id,
    proof_id uuid NOT NULL,
    proof_action text GENERATED ALWAYS AS (CASE source
        WHEN 'owner_answer' THEN 'human_request_answer' ELSE 'backup_retention_set' END) STORED,
    newest_count integer NOT NULL CHECK(newest_count BETWEEN 1 AND 1000),
    daily_days integer NOT NULL CHECK(daily_days BETWEEN 1 AND 366),
    confirmed_at timestamptz NOT NULL,
    UNIQUE(incarnation,proof_id),
    FOREIGN KEY(project_id,request_id,response_id,proof_id)
        REFERENCES request_responses(project_id,request_id,id,proof_id),
    FOREIGN KEY(proof_id,incarnation,proof_action)
        REFERENCES owner_proofs(challenge_id,incarnation,action),
    CHECK ((source = 'owner_answer' AND project_id IS NOT NULL AND request_id IS NOT NULL AND response_id IS NOT NULL)
        OR (source = 'owner_settings' AND project_id IS NULL AND request_id IS NULL AND response_id IS NULL))
);

CREATE TABLE orchestrator_designations (
    id uuid PRIMARY KEY, generation revision_number NOT NULL UNIQUE,
    revision revision_number NOT NULL, home_project_id entity_id NOT NULL REFERENCES projects,
    session_id entity_id NOT NULL REFERENCES sessions, session_generation revision_number NOT NULL,
    binding_scope entity_id NOT NULL, answer_project_id entity_id, request_id entity_id, response_id entity_id,
    owner_proof_id uuid REFERENCES owner_proofs, current boolean NOT NULL,
    authorized_at timestamptz NOT NULL, revoked_at timestamptz,
    FOREIGN KEY(answer_project_id,request_id,response_id) REFERENCES request_responses(project_id,request_id,id)
         MATCH FULL,
    CHECK (NOT current OR owner_proof_id IS NOT NULL)
);
CREATE UNIQUE INDEX only_one_orchestrator_designation_idx ON orchestrator_designations(current) WHERE current;
CREATE TABLE orchestrator_head (
    singleton boolean PRIMARY KEY DEFAULT true CHECK(singleton),
    revision bigint NOT NULL CHECK(revision >= 0), grant_id uuid NOT NULL,
    current_designation_id uuid REFERENCES orchestrator_designations,
    confirmation_seq bigint CHECK(confirmation_seq > 0),
    last_revocation_seq bigint CHECK(last_revocation_seq > 0)
);

CREATE TABLE conversations (
    project_id entity_id NOT NULL REFERENCES projects, id entity_id NOT NULL,
    revision revision_number NOT NULL, owner_participant boolean NOT NULL,
    created_at timestamptz NOT NULL, details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id)
);
CREATE TABLE conversation_participants (
    project_id entity_id NOT NULL, conversation_id entity_id NOT NULL,
    session_id entity_id NOT NULL REFERENCES sessions, generation revision_number,
    PRIMARY KEY(project_id,conversation_id,session_id),
    FOREIGN KEY(project_id,conversation_id) REFERENCES conversations
);

CREATE TABLE messages (
    project_id entity_id NOT NULL REFERENCES projects,
    id entity_id NOT NULL, revision revision_number NOT NULL,
    task_id entity_id, triage_id entity_id, epic_id entity_id, reply_to entity_id,
    conversation_id entity_id,
    author entity_id NOT NULL, author_session_id entity_id REFERENCES sessions,
    author_kind text NOT NULL CHECK(author_kind IN ('worker','owner','system','historical')),
    origin text NOT NULL, owner_proof_id uuid REFERENCES owner_proofs,
    kind text NOT NULL, audience text,
    effective_audience text NOT NULL CHECK(effective_audience IN ('all','holder','orchestrator')),
    body text NOT NULL,
    storage_order bigint NOT NULL UNIQUE DEFAULT nextval('record_storage_order'),
    requires_action boolean NOT NULL DEFAULT false, pickup_pending boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL, details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id), UNIQUE(project_id,task_id,id),
    FOREIGN KEY(project_id,task_id) REFERENCES tickets,
    FOREIGN KEY(project_id,conversation_id) REFERENCES conversations,
    CHECK (num_nonnulls(task_id,triage_id,epic_id) <= 1),
    CHECK ((author_kind = 'worker') = (author_session_id IS NOT NULL)),
    CHECK ((origin = 'owner_verified') = (owner_proof_id IS NOT NULL)),
    CHECK (origin <> 'owner_verified' OR author_kind = 'owner')
);
CREATE INDEX messages_owner_search_idx ON messages(project_id,task_id,storage_order) WHERE task_id IS NOT NULL;
CREATE INDEX messages_task_idx ON messages(project_id,task_id,created_at,id);
CREATE INDEX messages_triage_idx ON messages(project_id,triage_id,created_at,id);
ALTER TABLE direction_dispositions ADD FOREIGN KEY(project_id,task_id,direction_id)
    REFERENCES messages(project_id,task_id,id) DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX messages_pickup_idx ON messages(project_id,created_at,id) WHERE pickup_pending;

CREATE TABLE recipient_targets (
    project_id entity_id NOT NULL REFERENCES projects, id entity_id NOT NULL,
    revision revision_number NOT NULL, profile_id entity_id NOT NULL,
    session_id entity_id NOT NULL REFERENCES sessions, generation revision_number,
    source_principal entity_id NOT NULL, source_scope small_json NOT NULL,
    issued_at timestamptz, expires_at timestamptz NOT NULL,
    details small_json NOT NULL,
    PRIMARY KEY(project_id,id)
);
-- No live route uses recipient_targets while personal-assistant integration is disabled.
CREATE TABLE handoffs (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    task_id entity_id NOT NULL, from_attempt_id entity_id NOT NULL,
    target_session_id entity_id NOT NULL REFERENCES sessions,
    target_generation revision_number, target_domain entity_id NOT NULL,
    accepted_attempt_id entity_id, state text NOT NULL, created_at timestamptz NOT NULL,
    details small_json NOT NULL,
    PRIMARY KEY(project_id,id),
    FOREIGN KEY(project_id,task_id,from_attempt_id) REFERENCES attempts(project_id,task_id,id),
    FOREIGN KEY(project_id,task_id,accepted_attempt_id) REFERENCES attempts(project_id,task_id,id)
);

CREATE TABLE deliveries (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    storage_order bigint NOT NULL UNIQUE DEFAULT nextval('record_storage_order'),
    message_id entity_id NOT NULL, recipient_session_id entity_id NOT NULL,
    recipient_generation revision_number NOT NULL, recipient_attempt_id entity_id,
    recipient_role text, state text NOT NULL, push_state text, hook_state text,
    created_at timestamptz NOT NULL, acknowledged_at timestamptz, updated_at timestamptz,
    external_outcome text NOT NULL CHECK(external_outcome IN
        ('never_dispatched','definitively_refused','unknown','delivered','acknowledged')),
    provider_effect_id text, deduplication_ref entity_id,
    details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id)
);
CREATE INDEX deliveries_inbox_idx ON deliveries(recipient_session_id,recipient_generation,project_id,state,created_at,id);
CREATE INDEX deliveries_inbox_storage_idx ON deliveries(project_id,recipient_session_id,storage_order);
CREATE INDEX deliveries_message_idx ON deliveries(project_id,message_id,id);

CREATE TABLE attachments (
    project_id entity_id NOT NULL REFERENCES projects,
    id entity_id NOT NULL, revision revision_number NOT NULL,
    task_id entity_id, artifact_id entity_id, name text NOT NULL,
    mode text NOT NULL, availability text NOT NULL, sha256 sha256_digest, size byte_count,
    keep_original boolean NOT NULL DEFAULT false, unlinked boolean NOT NULL DEFAULT false,
    created_at timestamptz, details small_json NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY(project_id,id), FOREIGN KEY(project_id,task_id) REFERENCES tickets
);
CREATE INDEX attachments_ticket_idx ON attachments(project_id,task_id,unlinked,created_at,id);

CREATE TABLE objects (
    id uuid PRIMARY KEY, object_series_id uuid NOT NULL, project_id entity_id REFERENCES projects,
    ticket_id entity_id, kind text NOT NULL, revision revision_number NOT NULL,
    object_version revision_number NOT NULL, bucket text NOT NULL,
    bucket_role text NOT NULL DEFAULT 'managed' CHECK(bucket_role IN
        ('managed','portable_export','operator_recovery','quarantine')),
    object_key text COLLATE "C" NOT NULL, provider_version text,
    trash_key text COLLATE "C", trash_provider_version text,
    display_name text NOT NULL, size byte_count NOT NULL, sha256 sha256_digest NOT NULL,
    state text NOT NULL CHECK (state IN
        ('reserved','uploaded','verifying','available','missing','trash_pending','trashed','expired','quarantined')),
    retain_until timestamptz, hold boolean NOT NULL DEFAULT false, trashed_at timestamptz,
    trash_expires_at timestamptz, created_at timestamptz NOT NULL, updated_at timestamptz NOT NULL,
    UNIQUE(object_series_id,object_version), UNIQUE(bucket,object_key), UNIQUE(bucket,trash_key),
    UNIQUE(id,bucket_role),
    FOREIGN KEY(project_id,ticket_id) REFERENCES tickets,
    CHECK (ticket_id IS NULL OR project_id IS NOT NULL),
    CHECK (octet_length(object_key) BETWEEN 1 AND 1024),
    CHECK ((bucket_role = 'portable_export') = (object_key LIKE 'portable/%')),
    CHECK ((bucket_role = 'operator_recovery') = (object_key LIKE 'system/backups/%')),
    CHECK (trash_key IS NULL OR octet_length(trash_key) BETWEEN 1 AND 1024),
    CHECK (state <> 'trashed' OR (trash_key IS NOT NULL AND trashed_at IS NOT NULL
           AND trash_expires_at IS NOT NULL AND trash_expires_at >= trashed_at + interval '720 hours'))
);
CREATE INDEX objects_retention_idx ON objects(project_id,retain_until,ticket_id,id)
    WHERE bucket_role = 'managed' AND state IN ('available','trash_pending') AND retain_until IS NOT NULL;
CREATE INDEX objects_ticket_idx ON objects(project_id,ticket_id,kind,id);

CREATE TABLE object_references (
    object_id uuid NOT NULL REFERENCES objects,
    ref_kind text NOT NULL, ref_id entity_id NOT NULL, representation text NOT NULL,
    project_id entity_id REFERENCES projects, ticket_id entity_id, active boolean NOT NULL,
    PRIMARY KEY(object_id,ref_kind,ref_id,representation),
    FOREIGN KEY(project_id,ticket_id) REFERENCES tickets
);
CREATE INDEX objects_ref_owner_idx ON object_references(project_id,ref_kind,ref_id,active,object_id);

CREATE TABLE storage_holds (
    id entity_id PRIMARY KEY, project_id entity_id REFERENCES projects,
    object_id uuid REFERENCES objects, attachment_id entity_id,
    revision revision_number NOT NULL, owner_reference_id entity_id, kind text NOT NULL,
    state text NOT NULL, expires_at timestamptz, details small_json NOT NULL DEFAULT '{}'::jsonb,
    FOREIGN KEY(project_id,attachment_id) REFERENCES attachments
);
CREATE INDEX holds_object_idx ON storage_holds(object_id,expires_at,id) WHERE state = 'active';
CREATE INDEX holds_attachment_idx ON storage_holds(project_id,attachment_id,expires_at,id) WHERE state = 'active';

CREATE TABLE object_removal_intents (
    id uuid PRIMARY KEY, object_id uuid NOT NULL REFERENCES objects,
    live_revision revision_number NOT NULL,
    live_locator small_json NOT NULL, trash_locator small_json NOT NULL,
    state text NOT NULL CHECK(state IN ('copying','verified','admitted','reconciled','abandoned')),
    admitted_at timestamptz, finished_at timestamptz,
    CHECK ((state IN ('admitted','reconciled')) = (admitted_at IS NOT NULL)),
    CHECK (state <> 'reconciled' OR finished_at IS NOT NULL)
);
CREATE UNIQUE INDEX object_one_live_removal_idx ON object_removal_intents(object_id)
    WHERE state IN ('copying','verified','admitted');
CREATE TABLE clear_schedules (
    id uuid PRIMARY KEY, project_id entity_id NOT NULL REFERENCES projects,
    scope_digest sha256_digest NOT NULL, query_digest sha256_digest NOT NULL,
    item_count integer NOT NULL CHECK(item_count BETWEEN 0 AND 20000),
    logical_bytes byte_count NOT NULL, created_at timestamptz NOT NULL, expires_at timestamptz NOT NULL,
    CHECK(expires_at > created_at AND expires_at <= created_at + interval '30 minutes')
);
CREATE TABLE clear_schedule_items (
    schedule_id uuid NOT NULL REFERENCES clear_schedules ON DELETE CASCADE,
    ordinal integer NOT NULL CHECK(ordinal BETWEEN 0 AND 19999),
    object_id uuid NOT NULL REFERENCES objects, object_version revision_number NOT NULL,
    object_revision revision_number NOT NULL, policy_revision revision_number NOT NULL,
    ticket_revision revision_number, size byte_count NOT NULL, due_at timestamptz,
    state text NOT NULL CHECK(state IN ('future','eligible','held','trash_pending','trashed')),
    reason small_json NOT NULL,
    PRIMARY KEY(schedule_id,ordinal), UNIQUE(schedule_id,object_id)
);

CREATE TABLE uploads (
    id uuid PRIMARY KEY, object_id uuid NOT NULL REFERENCES objects,
    principal entity_id NOT NULL, grant_generation revision_number NOT NULL,
    staging_key text COLLATE "C" NOT NULL UNIQUE, staging_version text,
    expires_at timestamptz NOT NULL, state text NOT NULL, revision revision_number NOT NULL
);
CREATE INDEX uploads_expiry_idx ON uploads(expires_at,id);

CREATE TABLE portable_exports (
    id uuid PRIMARY KEY, backup_id entity_id NOT NULL,
    principal entity_id NOT NULL, scope_digest sha256_digest NOT NULL,
    incarnation uuid NOT NULL, format_version integer NOT NULL CHECK(format_version > 0),
    manifest_object uuid NOT NULL, manifest_digest sha256_digest NOT NULL,
    object_role text GENERATED ALWAYS AS ('portable_export'::text) STORED,
    published_at timestamptz NOT NULL,
    FOREIGN KEY(manifest_object,object_role) REFERENCES objects(id,bucket_role)
);
CREATE TABLE portable_export_items (
    export_id uuid NOT NULL REFERENCES portable_exports,
    object_id uuid NOT NULL, ordinal bigint NOT NULL CHECK(ordinal >= 0),
    object_role text GENERATED ALWAYS AS ('portable_export'::text) STORED,
    PRIMARY KEY(export_id,object_id), UNIQUE(export_id,ordinal),
    FOREIGN KEY(object_id,object_role) REFERENCES objects(id,bucket_role)
);

CREATE TABLE transfer_grants (
    id uuid PRIMARY KEY, object_id uuid NOT NULL REFERENCES objects,
    method text NOT NULL CHECK(method IN ('GET','PUT')),
    source_scope sha256_digest NOT NULL, generation revision_number NOT NULL,
    locator small_json NOT NULL, expected_bytes byte_count NOT NULL,
    range_from byte_count, range_to byte_count,
    hold_id entity_id REFERENCES storage_holds, upload_id uuid REFERENCES uploads,
    created_at timestamptz NOT NULL, expires_at timestamptz NOT NULL,
    issuer_id entity_id NOT NULL REFERENCES issuer_bindings, issuer_generation revision_number NOT NULL,
    portable_export_id uuid,
    object_role text GENERATED ALWAYS AS (CASE WHEN portable_export_id IS NULL
        THEN 'managed' ELSE 'portable_export' END) STORED,
    FOREIGN KEY(object_id,object_role) REFERENCES objects(id,bucket_role),
    FOREIGN KEY(portable_export_id,object_id) REFERENCES portable_export_items(export_id,object_id),
    CHECK (portable_export_id IS NULL OR (method = 'GET' AND range_from IS NULL AND range_to IS NULL)),
    CHECK (expires_at > created_at AND expires_at <= created_at + interval '5 minutes'),
    CHECK ((method = 'PUT' AND upload_id IS NOT NULL AND hold_id IS NULL AND range_from IS NULL AND range_to IS NULL)
        OR (method = 'GET' AND hold_id IS NOT NULL AND upload_id IS NULL)),
    CHECK ((range_from IS NULL AND range_to IS NULL) OR
        (range_from IS NOT NULL AND range_to IS NOT NULL AND range_to >= range_from
         AND expected_bytes BETWEEN 1 AND 8388608 AND range_to - range_from = expected_bytes - 1))
);
CREATE TABLE transfer_admissions (
    id uuid PRIMARY KEY, grant_id uuid NOT NULL REFERENCES transfer_grants,
    started_at timestamptz NOT NULL, deadline timestamptz NOT NULL, finished_at timestamptz,
    edge_ended_at timestamptz, proxy_ended_at timestamptz,
    CHECK (deadline > started_at AND deadline <= started_at + interval '15 minutes'),
    CHECK (edge_ended_at IS NULL OR edge_ended_at >= started_at),
    CHECK (proxy_ended_at IS NULL OR proxy_ended_at >= started_at),
    CHECK (finished_at IS NULL OR (edge_ended_at IS NOT NULL AND proxy_ended_at IS NOT NULL
        AND finished_at >= edge_ended_at AND finished_at >= proxy_ended_at))
);
CREATE INDEX transfer_admissions_grant_idx ON transfer_admissions(grant_id,deadline);
CREATE INDEX transfer_admissions_pending_idx ON transfer_admissions(deadline,grant_id)
    WHERE finished_at IS NULL;
CREATE TABLE legacy_principal_bindings (
    source_snapshot_id sha256_digest NOT NULL, legacy_principal entity_id NOT NULL,
    verified_principal entity_id NOT NULL, binding_kind text NOT NULL CHECK(binding_kind IN ('owner','worker')),
    proof_ref entity_id NOT NULL,
    PRIMARY KEY(source_snapshot_id,legacy_principal)
);
-- Private per-ID reservation also covers imported namespaces without a proved binding.
CREATE TABLE legacy_command_ids (
    command_id uuid PRIMARY KEY
);

CREATE TABLE commands (
    principal entity_id NOT NULL, command_id entity_id NOT NULL, project_id entity_id REFERENCES projects,
    method text, digest sha256_digest, legacy_digest text, incarnation uuid,
    admitted_at timestamptz, terminal_at timestamptz, replay_until timestamptz,
    state text NOT NULL CHECK(state IN ('accepted','succeeded','failed','expired')),
    protected_refcount integer NOT NULL DEFAULT 0 CHECK(protected_refcount >= 0),
    result small_json, payload_id uuid REFERENCES payloads, outcome_code text,
    receipt_kind text NOT NULL DEFAULT 'command' CHECK(receipt_kind IN ('command','operation_error')),
    semantic_committed boolean NOT NULL DEFAULT false,
    PRIMARY KEY(principal,command_id),
    UNIQUE(principal,command_id,receipt_kind),
    CHECK (digest IS NOT NULL OR legacy_digest IS NOT NULL),
    CHECK (receipt_kind <> 'operation_error' OR state IN ('failed','expired')),
    CHECK (state <> 'succeeded' OR semantic_committed),
    CHECK (NOT semantic_committed OR (receipt_kind = 'command' AND state IN ('succeeded','expired'))),
    CHECK (state NOT IN ('accepted','expired') OR (result IS NULL AND payload_id IS NULL))
);
CREATE INDEX commands_expire_idx ON commands(replay_until,principal,command_id)
    WHERE state IN ('succeeded','failed') AND protected_refcount = 0;

CREATE TABLE operations (
    id uuid PRIMARY KEY, principal entity_id NOT NULL, command_id entity_id NOT NULL,
    project_id entity_id REFERENCES projects, revision revision_number NOT NULL, method text NOT NULL,
    grant_generation revision_number, incarnation uuid NOT NULL,
    intent_digest sha256_digest, legacy_intent_digest text,
    state text NOT NULL CHECK(state IN ('queued','running','succeeded','failed')),
    first_terminal boolean GENERATED ALWAYS AS (method IN ('backup_create','media_round_delete')) STORED,
    recoverable boolean NOT NULL DEFAULT false, outcome_unknown boolean NOT NULL DEFAULT false,
    error_command_id entity_id,
    interruption_code text CHECK(interruption_code IN ('OPERATION_INTERRUPTED','OPERATION_RESTORED')),
    interruption_replay_until timestamptz,
    error_receipt_kind text GENERATED ALWAYS AS ('operation_error'::text) STORED,
    removal_scope text NOT NULL CHECK(removal_scope IN ('store','project')),
    captured_removal_epoch bigint CHECK(captured_removal_epoch >= 0),
    intent small_json, intent_payload_id uuid REFERENCES payloads,
    created_at timestamptz NOT NULL, started_at timestamptz, terminal_at timestamptz,
    UNIQUE(principal,command_id), FOREIGN KEY(principal,command_id) REFERENCES commands,
    FOREIGN KEY(principal,error_command_id,error_receipt_kind)
        REFERENCES commands(principal,command_id,receipt_kind),
    CHECK (removal_scope <> 'project' OR project_id IS NOT NULL),
    CHECK (intent_digest IS NOT NULL OR legacy_intent_digest IS NOT NULL),
    CHECK (NOT recoverable OR (state = 'failed' AND NOT first_terminal
        AND interruption_code IS DISTINCT FROM 'OPERATION_RESTORED')),
    CHECK (state <> 'failed' OR error_command_id IS NOT NULL OR interruption_code IS NOT NULL),
    CHECK (interruption_code IS NULL OR state = 'failed'),
    CHECK ((interruption_code IS NULL) = (interruption_replay_until IS NULL)),
    CHECK (state <> 'succeeded' OR NOT outcome_unknown),
    CHECK (error_command_id IS DISTINCT FROM command_id),
    CHECK ((state IN ('succeeded','failed')) = (terminal_at IS NOT NULL))
);
CREATE UNIQUE INDEX operations_error_receipt_idx ON operations(principal,error_command_id)
    WHERE error_command_id IS NOT NULL;
CREATE INDEX operations_error_removal_scope_idx ON operations(removal_scope,project_id,principal,error_command_id)
    WHERE error_command_id IS NOT NULL;

CREATE FUNCTION keep_operation_receipt_binding() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF ROW(NEW.principal, NEW.command_id, NEW.project_id, NEW.method, NEW.incarnation,
           NEW.intent_digest, NEW.legacy_intent_digest, NEW.removal_scope)
           IS DISTINCT FROM
       ROW(OLD.principal, OLD.command_id, OLD.project_id, OLD.method, OLD.incarnation,
           OLD.intent_digest, OLD.legacy_intent_digest, OLD.removal_scope)
       OR (OLD.error_command_id IS NOT NULL AND NEW.error_command_id IS DISTINCT FROM OLD.error_command_id)
    THEN
        RAISE EXCEPTION 'operation receipt binding is immutable' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER operations_receipt_binding BEFORE UPDATE ON operations
    FOR EACH ROW EXECUTE FUNCTION keep_operation_receipt_binding();

-- A scrubbed semantic success can still establish completion. Its result remains expired.
-- Startup uses the active view. Isolated import supplies the verified captured source incarnation.
CREATE FUNCTION operation_semantic_commits_for(enclosing_incarnation uuid)
RETURNS TABLE(operation_id uuid, principal entity_id, command_id entity_id,
              receipt_state text, replay_until timestamptz)
LANGUAGE sql STABLE AS $$
    SELECT o.id AS operation_id, c.principal, c.command_id, c.state AS receipt_state, c.replay_until
    FROM checklist.operations o JOIN checklist.commands c
        ON c.principal = o.principal AND c.command_id = o.command_id
        AND c.project_id IS NOT DISTINCT FROM o.project_id AND c.method = o.method
        AND c.incarnation = o.incarnation AND c.digest IS NOT DISTINCT FROM o.intent_digest
        AND c.legacy_digest IS NOT DISTINCT FROM o.legacy_intent_digest
    WHERE o.incarnation = enclosing_incarnation AND c.semantic_committed;
$$;
CREATE VIEW operation_semantic_commits AS
    SELECT evidence.* FROM installation i
    CROSS JOIN LATERAL operation_semantic_commits_for(i.incarnation) evidence;

CREATE SEQUENCE cleanup_backup_proof_order AS bigint;

CREATE TABLE storage_jobs (
    id entity_id PRIMARY KEY, project_id entity_id REFERENCES projects, task_id entity_id,
    cause text, media_round_id entity_id, descriptor_page_generation entity_id,
    storage_order bigint NOT NULL UNIQUE DEFAULT nextval('record_storage_order'),
    round_family text GENERATED ALWAYS AS ('media_round'::text) STORED,
    revision revision_number NOT NULL, kind text NOT NULL, state text NOT NULL,
    parent_principal entity_id, parent_command_id entity_id,
    created_at timestamptz, updated_at timestamptz, completed_at timestamptz,
    selected_bytes byte_count, retained_bytes byte_count, cleared_bytes byte_count,
    details small_json NOT NULL DEFAULT '{}'::jsonb,
    item_count bigint CHECK(item_count >= 0), processed_count bigint CHECK(processed_count >= 0),
    last_error_code text, summary small_json NOT NULL DEFAULT '{}'::jsonb,
    legacy_backup_seen_rowid bigint,
    last_backup_proof_order bigint,
    legacy_copy_retry_consumed boolean NOT NULL DEFAULT false,
    UNIQUE(project_id,id),
    FOREIGN KEY(project_id,task_id) REFERENCES tickets,
    FOREIGN KEY(parent_principal,parent_command_id) REFERENCES commands MATCH FULL
        DEFERRABLE INITIALLY DEFERRED,
    CHECK ((cause IS NOT DISTINCT FROM 'media_round_delete') = (media_round_id IS NOT NULL)),
    CHECK (task_id IS NULL OR project_id IS NOT NULL),
    CHECK (media_round_id IS NULL OR (project_id IS NOT NULL AND task_id IS NULL))
);
CREATE INDEX storage_jobs_scope_idx ON storage_jobs(project_id,task_id,kind,created_at,id);
CREATE INDEX storage_jobs_media_round_idx ON storage_jobs(project_id,media_round_id,storage_order DESC)
    WHERE media_round_id IS NOT NULL;
CREATE TABLE storage_job_descriptor_pages (
    project_id entity_id NOT NULL, job_id entity_id NOT NULL, page_id entity_id NOT NULL,
    page_generation entity_id NOT NULL, first_item bigint NOT NULL CHECK(first_item >= 0),
    item_count integer NOT NULL CHECK(item_count > 0),
    legacy_backup_seen_rowid bigint,
    last_backup_proof_order bigint,
    legacy_copy_retry_consumed boolean NOT NULL DEFAULT false,
    PRIMARY KEY(job_id,page_generation,first_item), UNIQUE(project_id,page_id),
    FOREIGN KEY(project_id,job_id) REFERENCES storage_jobs(project_id,id)
);
CREATE TABLE storage_job_items (
    job_id entity_id NOT NULL REFERENCES storage_jobs, section text NOT NULL,
    ordinal bigint NOT NULL CHECK (ordinal >= 0), object_id uuid REFERENCES objects,
    state text, reason text, size byte_count, sha256 sha256_digest,
    descriptor small_json NOT NULL,
    PRIMARY KEY(job_id,section,ordinal)
);

CREATE TABLE cleanup_previews (
    project_id entity_id NOT NULL, id entity_id NOT NULL, preview_id entity_id NOT NULL,
    task_id entity_id NOT NULL, revision revision_number NOT NULL,
    task_revision revision_number NOT NULL, settings_revision revision_number NOT NULL,
    plan_fingerprint text NOT NULL, created_at timestamptz NOT NULL,
    expires_at timestamptz, applied_job_id entity_id, historical boolean NOT NULL,
    details small_json NOT NULL, payload_id uuid REFERENCES payloads,
    PRIMARY KEY(project_id,id),
    FOREIGN KEY(project_id,task_id) REFERENCES tickets,
    FOREIGN KEY(applied_job_id) REFERENCES storage_jobs(id),
    CHECK(expires_at >= created_at)
);
CREATE INDEX cleanup_previews_hash_idx ON cleanup_previews(project_id,task_id,plan_fingerprint);
CREATE TABLE project_cleanup_heads (
    project_id entity_id PRIMARY KEY REFERENCES projects,
    first_receipt_id entity_id REFERENCES storage_jobs(id),
    planning small_json NOT NULL DEFAULT '{}'::jsonb,
    pass_results small_json NOT NULL DEFAULT '[]'::jsonb
);

CREATE TABLE worker_jobs (
    id uuid PRIMARY KEY, kind text NOT NULL, dedupe_key entity_id NOT NULL,
    project_id entity_id REFERENCES projects, machine_id entity_id REFERENCES issuer_bindings,
    target_id entity_id NOT NULL, state text NOT NULL CHECK(state IN ('ready','leased','complete','failed','suspended')),
    available_at timestamptz NOT NULL, lease_until timestamptz,
    lease_epoch bigint NOT NULL DEFAULT 0, lease_owner uuid,
    attempt_count integer NOT NULL DEFAULT 0 CHECK(attempt_count >= 0),
    expected_target_generation revision_number, last_error_code text,
    UNIQUE (kind,dedupe_key)
);
CREATE INDEX worker_jobs_ready_idx ON worker_jobs(kind,machine_id,available_at,id) WHERE state = 'ready';
CREATE INDEX worker_jobs_reclaim_idx ON worker_jobs(kind,lease_until,id) WHERE state = 'leased';

CREATE TABLE delivery_effect_attempts (
    project_id entity_id NOT NULL, delivery_id entity_id NOT NULL,
    ordinal integer NOT NULL CHECK(ordinal >= 0), intent_id uuid NOT NULL,
    job_id uuid NOT NULL REFERENCES worker_jobs, lease_epoch bigint NOT NULL CHECK(lease_epoch > 0),
    recipient_generation revision_number NOT NULL, admitted_at timestamptz NOT NULL,
    outcome text NOT NULL CHECK(outcome IN ('unknown','definitively_refused','delivered')),
    provider_effect_id text, deduplication_ref entity_id,
    PRIMARY KEY(project_id,delivery_id,ordinal),
    FOREIGN KEY(project_id,delivery_id) REFERENCES deliveries
);
CREATE INDEX delivery_effect_attempts_intent_idx ON delivery_effect_attempts(intent_id);
CREATE TABLE backup_generations (
    id entity_id PRIMARY KEY, revision revision_number NOT NULL,
    state text NOT NULL, created_at timestamptz NOT NULL, completed_at timestamptz,
    manifest_object uuid, manifest_sha256 sha256_digest, applied_event_head bigint,
    manifest_role text GENERATED ALWAYS AS ('operator_recovery'::text) STORED,
    cleanup_proof_order bigint UNIQUE,
    object_count bigint, logical_bytes byte_count, pinned boolean NOT NULL DEFAULT false,
    verified_at timestamptz, details small_json NOT NULL DEFAULT '{}'::jsonb,
    FOREIGN KEY(manifest_object,manifest_role) REFERENCES objects(id,bucket_role),
    CHECK (cleanup_proof_order IS NULL OR (cleanup_proof_order > 0
        AND state IN ('complete','retiring','retired') AND verified_at IS NOT NULL)),
    CHECK (state <> 'retired' OR manifest_object IS NULL)
);
CREATE INDEX backups_recent_idx ON backup_generations(completed_at,id) WHERE state = 'complete';
CREATE VIEW cleanup_backup_generations AS
    SELECT id, cleanup_proof_order FROM backup_generations
    WHERE state = 'complete' AND cleanup_proof_order IS NOT NULL;
ALTER TABLE portable_exports ADD FOREIGN KEY(backup_id) REFERENCES backup_generations;
ALTER TABLE storage_jobs ADD FOREIGN KEY(last_backup_proof_order) REFERENCES backup_generations(cleanup_proof_order);
ALTER TABLE storage_job_descriptor_pages ADD FOREIGN KEY(last_backup_proof_order)
    REFERENCES backup_generations(cleanup_proof_order);
CREATE TABLE backup_capture_barriers (
    backup_id entity_id PRIMARY KEY REFERENCES backup_generations,
    state text NOT NULL CHECK(state IN ('draining','capturing','published','aborted')),
    source_head bigint CHECK(source_head >= 0),
    source_snapshot_digest sha256_digest,
    CHECK(state <> 'published' OR (source_head IS NOT NULL AND source_snapshot_digest IS NOT NULL))
);

CREATE TABLE backup_capture_locators (
    backup_id entity_id NOT NULL REFERENCES backup_capture_barriers,
    object_id uuid NOT NULL REFERENCES objects, size byte_count NOT NULL,
    sha256 sha256_digest NOT NULL, locator small_json NOT NULL,
    released_at timestamptz, PRIMARY KEY(backup_id,object_id)
);
CREATE INDEX backup_capture_live_locator_idx ON backup_capture_locators(object_id,backup_id)
    WHERE released_at IS NULL;
CREATE TABLE backup_objects (
    backup_id entity_id NOT NULL REFERENCES backup_generations,
    object_id uuid NOT NULL REFERENCES objects, sha256 sha256_digest NOT NULL,
    size byte_count NOT NULL, locator text NOT NULL, provider_version text,
    verified_at timestamptz NOT NULL,
    PRIMARY KEY(backup_id,object_id)
);
CREATE INDEX backup_object_proof_idx ON backup_objects(object_id,sha256,backup_id);

CREATE TABLE backup_object_pins (
    backup_id entity_id NOT NULL, object_id uuid NOT NULL,
    cleanup_job_id uuid NOT NULL REFERENCES worker_jobs,
    created_at timestamptz NOT NULL, released_at timestamptz,
    PRIMARY KEY(backup_id,object_id,cleanup_job_id),
    FOREIGN KEY(backup_id,object_id) REFERENCES backup_objects
);
CREATE INDEX backup_pins_live_idx ON backup_object_pins(backup_id,object_id)
    WHERE released_at IS NULL;

CREATE TABLE project_revisions (
    project_id entity_id NOT NULL REFERENCES projects, id entity_id NOT NULL,
    family text NOT NULL CHECK(family IN ('policy_revision','project_context_revision','taxonomy_revision')),
    revision revision_number NOT NULL, version revision_number NOT NULL, created_at timestamptz,
    details small_json NOT NULL, payload_id uuid REFERENCES payloads,
    PRIMARY KEY(project_id,id), UNIQUE(project_id,family,version)
);

CREATE TABLE batches (
    project_id entity_id NOT NULL, id entity_id NOT NULL, revision revision_number NOT NULL,
    triage_id entity_id, phase text NOT NULL, policy_revision revision_number NOT NULL,
    triage_revision revision_number, digest sha256_digest NOT NULL, created_at timestamptz,
    details small_json NOT NULL,
    PRIMARY KEY(project_id,id), FOREIGN KEY(project_id,triage_id) REFERENCES triages
);
CREATE INDEX batches_triage_idx ON batches(project_id,triage_id,created_at,id);
CREATE TABLE batch_members (
    project_id entity_id NOT NULL, batch_id entity_id NOT NULL, ordinal integer NOT NULL,
    task_id entity_id NOT NULL, expected_revision revision_number, snapshot small_json NOT NULL,
    PRIMARY KEY(project_id,batch_id,ordinal),
    FOREIGN KEY(project_id,batch_id) REFERENCES batches,
    FOREIGN KEY(project_id,task_id) REFERENCES tickets
);
CREATE INDEX batch_members_task_idx ON batch_members(project_id,task_id,batch_id);

CREATE TABLE query_snapshots (
    id uuid PRIMARY KEY, scope_sha256 sha256_digest NOT NULL,
    query_sha256 sha256_digest NOT NULL, expires_at timestamptz NOT NULL,
    payload_id uuid NOT NULL REFERENCES payloads
);
CREATE INDEX query_snapshot_expiry_idx ON query_snapshots(expires_at);

-- Reserve event identities independent of month. Retiring a partition leaves its IDs reserved.
CREATE TABLE event_ids (
    id entity_id PRIMARY KEY, seq bigint NOT NULL UNIQUE,
    occurred_at timestamptz NOT NULL, UNIQUE(id,seq,occurred_at)
);
CREATE TABLE events (
    seq bigint NOT NULL, occurred_at timestamptz NOT NULL, id entity_id NOT NULL,
    project_id entity_id REFERENCES projects, entity_id entity_id,
    actor entity_id NOT NULL, kind text NOT NULL, entity_kind text, entity_revision revision_number,
    visibility text NOT NULL, visibility_key entity_id, owner_proof_id uuid REFERENCES owner_proofs,
    payload small_json NOT NULL, PRIMARY KEY(occurred_at,seq),
    FOREIGN KEY(id,seq,occurred_at) REFERENCES event_ids(id,seq,occurred_at)
) PARTITION BY RANGE(occurred_at);
CREATE INDEX events_catchup_idx ON events(seq);
CREATE INDEX events_scope_idx ON events(project_id,seq);
CREATE INDEX events_entity_idx ON events(project_id,entity_id,seq);
CREATE TABLE events_default PARTITION OF events DEFAULT;
-- The empty default catches a missing range during qualification. Production admission requires
-- an empty default and the required monthly partitions. See schema.md.

-- The colder workflow families still have explicit owned rows and bounded typed projections.
CREATE TABLE workflow_records (
    id entity_id PRIMARY KEY, project_id entity_id REFERENCES projects, task_id entity_id,
    family text NOT NULL, revision revision_number NOT NULL,
    parent_id entity_id, state text, actor entity_id, created_at timestamptz,
    details small_json NOT NULL, payload_id uuid REFERENCES payloads,
    UNIQUE(project_id,id,family),
    FOREIGN KEY(project_id,task_id) REFERENCES tickets
);
CREATE INDEX workflow_records_scope_idx ON workflow_records(project_id,family,task_id,created_at,id);
CREATE INDEX workflow_records_parent_idx ON workflow_records(project_id,family,parent_id,id);

CREATE TABLE import_records (
    project_id entity_id NOT NULL REFERENCES projects, id entity_id NOT NULL,
    revision revision_number NOT NULL, import_receipt_id entity_id NOT NULL,
    source_namespace text NOT NULL, source_family text NOT NULL, source_id text, source_digest sha256_digest,
    receipt_family text GENERATED ALWAYS AS ('import_receipt'::text) STORED,
    details small_json NOT NULL, payload_id uuid REFERENCES payloads,
    PRIMARY KEY(project_id,id),
    FOREIGN KEY(project_id,import_receipt_id,receipt_family) REFERENCES workflow_records(project_id,id,family)
);
CREATE INDEX import_records_receipt_idx ON import_records(project_id,import_receipt_id,id);

CREATE TABLE media_records (
    id entity_id PRIMARY KEY, project_id entity_id NOT NULL REFERENCES projects, revision revision_number NOT NULL,
    family text NOT NULL, type_id entity_id, round_id entity_id, item_id entity_id, task_id entity_id,
    state text, origin text, owner_proof_id uuid REFERENCES owner_proofs, authored_at timestamptz,
    details small_json NOT NULL, payload_id uuid REFERENCES payloads,
    UNIQUE(project_id,id,family),
    FOREIGN KEY(project_id,task_id) REFERENCES tickets,
    CHECK ((origin IS NOT DISTINCT FROM 'owner_verified') = (owner_proof_id IS NOT NULL))
);
CREATE INDEX media_records_scope_idx ON media_records(project_id,family,round_id,item_id,state,id);
CREATE INDEX media_records_type_idx ON media_records(project_id,type_id,family,id);
ALTER TABLE storage_jobs ADD FOREIGN KEY(project_id,media_round_id,round_family)
    REFERENCES media_records(project_id,id,family) DEFERRABLE INITIALLY DEFERRED;

CREATE TABLE internal_receipts (
    id entity_id PRIMARY KEY, project_id entity_id REFERENCES projects, family text NOT NULL,
    revision revision_number NOT NULL, subject_id entity_id, state text,
    created_at timestamptz, details small_json NOT NULL, payload_id uuid REFERENCES payloads
);
CREATE INDEX internal_receipts_scope_idx ON internal_receipts(project_id,family,created_at,id);
