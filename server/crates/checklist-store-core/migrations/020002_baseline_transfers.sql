SET LOCAL search_path TO checklist, pg_catalog;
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
