SET LOCAL search_path TO checklist, pg_catalog;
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

