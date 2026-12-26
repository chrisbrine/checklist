-- CL-744: Provider-neutral external issue integration storage
-- (docs/external-integrations.md §§2.1, 2.3).
SET LOCAL search_path TO checklist, pg_catalog;

CREATE TABLE integration_connections (
    id entity_id PRIMARY KEY,
    provider_id text NOT NULL CHECK (provider_id ~ '^[a-z0-9][a-z0-9_-]{0,63}$'),
    host text NOT NULL CHECK (octet_length(btrim(host)) BETWEEN 1 AND 255),
    account_display text NOT NULL,
    setup_method text NOT NULL CHECK (setup_method IN ('app_flow', 'token', 'vault_reference')),
    credential_kind text NOT NULL,
    credential_ciphertext bytea
        CHECK (credential_ciphertext IS NULL OR octet_length(credential_ciphertext) > 0),
    credential_key_version smallint,
    vault_secret_name text
        CHECK (vault_secret_name IS NULL OR octet_length(btrim(vault_secret_name)) > 0),
    granted_scopes jsonb NOT NULL DEFAULT '[]'::jsonb,
    missing_permissions jsonb NOT NULL DEFAULT '[]'::jsonb,
    permission_summary text NOT NULL DEFAULT '',
    state text NOT NULL CHECK (state IN ('active', 'needs_attention', 'revoked')),
    reason_code text CHECK (reason_code IS NULL OR reason_code IN (
        'credential_rejected',
        'credential_expired',
        'permission_missing',
        'approval_pending',
        'installation_missing',
        'vault_unavailable'
    )),
    expires_at timestamptz,
    last_checked_at timestamptz,
    revision revision_number NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    created_by text NOT NULL,
    updated_at timestamptz NOT NULL,
    revoked_at timestamptz,
    CHECK (
        (state = 'revoked'
            AND credential_ciphertext IS NULL
            AND credential_key_version IS NULL
            AND vault_secret_name IS NULL
            AND revoked_at IS NOT NULL)
        OR (state IN ('active', 'needs_attention')
            AND revoked_at IS NULL
            AND ((credential_ciphertext IS NOT NULL
                  AND credential_key_version IS NOT NULL
                  AND credential_key_version > 0
                  AND vault_secret_name IS NULL)
                OR (credential_ciphertext IS NULL
                  AND credential_key_version IS NULL
                  AND vault_secret_name IS NOT NULL)))
    )
);
CREATE INDEX integration_connections_provider_state_idx
    ON integration_connections (provider_id, state, id);
CREATE INDEX integration_connections_state_updated_idx
    ON integration_connections (state, updated_at DESC, id);

CREATE TABLE integration_links (
    id entity_id PRIMARY KEY,
    connection_id entity_id NOT NULL REFERENCES integration_connections (id),
    provider_id text NOT NULL CHECK (provider_id ~ '^[a-z0-9][a-z0-9_-]{0,63}$'),
    host text NOT NULL CHECK (octet_length(btrim(host)) BETWEEN 1 AND 255),
    external_scope text NOT NULL CHECK (octet_length(btrim(external_scope)) BETWEEN 1 AND 512),
    scope_display text NOT NULL,
    visibility text NOT NULL CHECK (visibility IN ('public', 'private', 'unknown')),
    project_id entity_id NOT NULL REFERENCES projects (id),
    epic_mode text NOT NULL CHECK (epic_mode IN ('existing', 'create_on_first_item')),
    epic_id entity_id,
    epic_name_template text,
    triage_id entity_id,
    filters jsonb NOT NULL DEFAULT '{}'::jsonb,
    start_mode text NOT NULL CHECK (start_mode IN ('all_open', 'only_new')),
    start_mode_locked boolean NOT NULL DEFAULT false,
    initial_cutoff_at timestamptz,
    write_back_config jsonb NOT NULL,
    activity_notes_enabled boolean NOT NULL DEFAULT true,
    per_run_cap integer NOT NULL DEFAULT 25 CHECK (per_run_cap BETWEEN 1 AND 100),
    webhook_secret_ciphertext bytea,
    state text NOT NULL CHECK (state IN ('active', 'paused_restore', 'no_account')),
    health_state text NOT NULL CHECK (health_state IN ('healthy', 'needs_attention')),
    last_error_code text,
    cursor_state jsonb NOT NULL DEFAULT '{}'::jsonb,
    last_run_summary jsonb,
    revision revision_number NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    created_by text NOT NULL,
    updated_at timestamptz NOT NULL,
    removed_at timestamptz,
    CHECK (epic_mode <> 'existing' OR epic_id IS NOT NULL),
    CHECK (removed_at IS NULL OR webhook_secret_ciphertext IS NULL),
    FOREIGN KEY (project_id, epic_id) REFERENCES epics (project_id, id),
    FOREIGN KEY (project_id, triage_id) REFERENCES triages (project_id, id)
        ON DELETE SET NULL (triage_id)
);
CREATE UNIQUE INDEX integration_links_active_scope_uidx
    ON integration_links (provider_id, host, external_scope)
    WHERE removed_at IS NULL;
CREATE INDEX integration_links_project_idx
    ON integration_links (project_id, removed_at, id);
CREATE INDEX integration_links_connection_idx
    ON integration_links (connection_id, removed_at, id);
CREATE INDEX integration_links_epic_idx
    ON integration_links (project_id, epic_id)
    WHERE epic_id IS NOT NULL;
CREATE INDEX integration_links_state_project_idx
    ON integration_links (state, project_id, id)
    WHERE removed_at IS NULL;
CREATE INDEX integration_links_project_provider_idx
    ON integration_links (project_id, provider_id, id)
    WHERE removed_at IS NULL;

CREATE TABLE external_items (
    id entity_id PRIMARY KEY,
    provider_id text NOT NULL CHECK (provider_id ~ '^[a-z0-9][a-z0-9_-]{0,63}$'),
    host text NOT NULL,
    external_scope text NOT NULL,
    external_id text NOT NULL,
    regression_generation integer NOT NULL DEFAULT 0 CHECK (regression_generation >= 0),
    external_key text NOT NULL,
    short_ref text NOT NULL,
    url text NOT NULL,
    project_id entity_id NOT NULL REFERENCES projects (id),
    link_id entity_id REFERENCES integration_links (id),
    task_id entity_id,
    relation_kind text NOT NULL CHECK (relation_kind IN ('imported', 'linked')),
    disposition text NOT NULL CHECK (disposition IN (
        'imported',
        'linked',
        'skipped_closed',
        'skipped_only_new',
        'tombstone_purged',
        'unlinked',
        'resolved_then_regressed'
    )),
    normalized_state text NOT NULL CHECK (normalized_state IN (
        'open', 'closed', 'resolved', 'ignored', 'unknown'
    )),
    state_label text NOT NULL,
    visibility text NOT NULL CHECK (visibility IN ('public', 'private', 'unknown')),
    counts jsonb,
    first_retrieved_at timestamptz NOT NULL,
    last_external_updated_at timestamptz,
    observed_at timestamptz NOT NULL,
    content_sha256 sha256_digest NOT NULL,
    snapshot_attachment_id entity_id,
    checklist_resolved_at timestamptz,
    checklist_closed_by_action_id entity_id,
    latest_activity_summary text,
    last_error_code text CHECK (last_error_code IS NULL OR last_error_code IN (
        'item_deleted_or_transferred',
        'rate_limited',
        'provider_unreachable',
        'attachment_access_denied',
        'attachment_too_large',
        'attachment_host_disallowed'
    )),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CONSTRAINT external_items_identity_generation_uidx
        UNIQUE (provider_id, host, external_scope, external_id, regression_generation),
    FOREIGN KEY (project_id, task_id) REFERENCES tickets (project_id, id),
    CHECK (disposition NOT IN ('imported', 'linked') OR task_id IS NOT NULL)
);
CREATE UNIQUE INDEX external_items_active_ticket_uidx
    ON external_items (provider_id, host, external_scope, external_id)
    WHERE task_id IS NOT NULL AND disposition IN ('imported', 'linked');
CREATE INDEX external_items_project_task_idx
    ON external_items (project_id, task_id, id);
CREATE INDEX external_items_link_disposition_idx
    ON external_items (link_id, disposition, updated_at DESC);
CREATE INDEX external_items_project_provider_state_idx
    ON external_items (project_id, provider_id, normalized_state, task_id);

CREATE TABLE integration_actions (
    id entity_id PRIMARY KEY,
    project_id entity_id NOT NULL REFERENCES projects (id),
    task_id entity_id NOT NULL,
    external_item_id entity_id NOT NULL REFERENCES external_items (id),
    link_id entity_id NOT NULL REFERENCES integration_links (id),
    connection_id entity_id NOT NULL REFERENCES integration_connections (id),
    trigger_event text NOT NULL CHECK (trigger_event IN ('done', 'cancel', 'reopen')),
    action_kind text NOT NULL CHECK (action_kind IN (
        'comment', 'close_completed', 'close_not_planned', 'reopen', 'resolve', 'unresolve'
    )),
    idempotency_marker text NOT NULL UNIQUE,
    comment_body text NOT NULL,
    commit_sha text,
    state text NOT NULL CHECK (state IN (
        'pending', 'leased', 'applied', 'skipped', 'failed', 'canceled_disconnect'
    )),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    max_attempts integer NOT NULL DEFAULT 10 CHECK (max_attempts > 0),
    due_at timestamptz NOT NULL,
    lease_owner text,
    lease_expires_at timestamptz,
    last_error_code text,
    receipt_json jsonb,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    completed_at timestamptz,
    FOREIGN KEY (project_id, task_id) REFERENCES tickets (project_id, id),
    CHECK ((state = 'leased') = (lease_owner IS NOT NULL AND lease_expires_at IS NOT NULL)),
    CHECK ((state IN ('applied', 'skipped', 'failed', 'canceled_disconnect'))
        = (completed_at IS NOT NULL))
);
CREATE INDEX integration_actions_due_idx
    ON integration_actions (state, due_at, id)
    WHERE state IN ('pending', 'leased');
CREATE INDEX integration_actions_ticket_unsettled_idx
    ON integration_actions (project_id, task_id, id)
    WHERE state IN ('pending', 'leased');
CREATE INDEX integration_actions_ticket_history_idx
    ON integration_actions (project_id, task_id, created_at DESC, id);
CREATE INDEX integration_actions_connection_unsettled_idx
    ON integration_actions (connection_id, state)
    WHERE state IN ('pending', 'leased');
CREATE INDEX integration_actions_link_unsettled_idx
    ON integration_actions (link_id, state)
    WHERE state IN ('pending', 'leased');

CREATE TABLE integration_check_runs (
    id entity_id PRIMARY KEY,
    scope_kind text NOT NULL CHECK (scope_kind IN ('global', 'project')),
    project_id entity_id REFERENCES projects (id),
    trigger text NOT NULL CHECK (trigger IN ('schedule', 'agent', 'owner', 'webhook_nudge')),
    triggered_by text NOT NULL,
    state text NOT NULL CHECK (state IN ('queued', 'waiting', 'running', 'succeeded', 'failed')),
    wait_reason text CHECK (wait_reason IN (
        'backup_capture', 'write_admission_closed', 'quiescence'
    )),
    links_total integer NOT NULL DEFAULT 0 CHECK (links_total >= 0),
    links_done integer NOT NULL DEFAULT 0 CHECK (links_done >= 0),
    current_scope text,
    counts jsonb NOT NULL DEFAULT '{"new":0,"skipped":0,"carried_over":0,"failed":0}'::jsonb,
    per_link_results jsonb NOT NULL DEFAULT '[]'::jsonb,
    started_at timestamptz,
    finished_at timestamptz,
    created_at timestamptz NOT NULL,
    CHECK ((scope_kind = 'project') = (project_id IS NOT NULL)),
    CHECK ((state = 'waiting') = (wait_reason IS NOT NULL)),
    CHECK ((state IN ('succeeded', 'failed')) = (finished_at IS NOT NULL))
);
CREATE INDEX integration_check_runs_state_created_idx
    ON integration_check_runs (state, created_at DESC, id);
CREATE INDEX integration_check_runs_scope_created_idx
    ON integration_check_runs (scope_kind, project_id, created_at DESC, id);

CREATE TABLE integration_check_run_observers (
    run_id entity_id NOT NULL REFERENCES integration_check_runs (id) ON DELETE CASCADE,
    operation_id uuid NOT NULL UNIQUE REFERENCES operations (id),
    scope_kind text NOT NULL CHECK (scope_kind IN ('global', 'project')),
    project_id entity_id REFERENCES projects (id),
    joined boolean NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (run_id, operation_id),
    CHECK ((scope_kind = 'project') = (project_id IS NOT NULL))
);

ALTER TABLE installation
    ADD COLUMN integration_check_interval_hours integer DEFAULT 48
        CHECK (integration_check_interval_hours IS NULL
            OR (integration_check_interval_hours >= 24
                AND integration_check_interval_hours <= 720)),
    ADD COLUMN integration_settings_revision revision_number NOT NULL DEFAULT 1;
