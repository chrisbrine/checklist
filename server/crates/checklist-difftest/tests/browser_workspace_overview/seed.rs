use crate::fixtures::{Fixture, OWNER_ID, OWNER_PRINCIPAL};
use serde_json::json;
use uuid::Uuid;

pub(crate) const PROJ_ALPHA: &str = "proj-alpha";
pub(crate) const PROJ_BETA: &str = "proj-beta";
pub(crate) const PROJ_HIDDEN: &str = "proj-hidden";
pub(crate) const PROJ_ARCHIVED: &str = "proj-archived";

pub(crate) async fn insert_project(
    fixture: &Fixture,
    id: &str,
    name: &str,
    prefix: &str,
    archived: bool,
) {
    sqlx::query(
        "INSERT INTO checklist.projects
         (id, revision, name, key_prefix, archived, agent_rule_changes, policy_revision,
          taxonomy_revision, settings_revision, context_revision, closed_days,
          next_ticket_number, next_epic_number, next_triage_number)
         VALUES ($1, 1, $2, $3, $4, 'allowed', 1, 1, 1, 1, 30, 1, 1, 1)",
    )
    .bind(id)
    .bind(name)
    .bind(prefix)
    .bind(archived)
    .execute(&fixture.pool)
    .await
    .unwrap();
    seed_project_fences(fixture, id).await;
    seed_default_taxonomy(fixture, id, prefix).await;
}

async fn seed_project_fences(fixture: &Fixture, id: &str) {
    sqlx::query("INSERT INTO checklist.project_work_fences VALUES ($1)")
        .bind(id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)")
        .bind(id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    crate::fixtures::grant_owner_project(&fixture.pool, id).await;
}

async fn seed_default_taxonomy(fixture: &Fixture, project_id: &str, prefix: &str) {
    sqlx::query(
        "INSERT INTO checklist.epics (project_id, id, key, revision, name)
         VALUES ($1, 'epic', $2, 1, 'Main')",
    )
    .bind(project_id)
    .bind(format!("{prefix}-E1"))
    .execute(&fixture.pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order)
         SELECT $1, s.id, 1, s.name, s.cat, s.ord FROM (VALUES
            ('queued', 'Queued', 'queued', 1),
            ('active', 'In progress', 'active', 2),
            ('review', 'Review', 'review', 3),
            ('blocked', 'Blocked', 'blocked', 4),
            ('done', 'Done', 'done', 5),
            ('canceled', 'Canceled', 'canceled', 6)
         ) AS s(id, name, cat, ord)",
    )
    .bind(project_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

pub(crate) async fn seed_projects_bulk(fixture: &Fixture, ids: &[String], names: &[String]) {
    sqlx::query(
        "INSERT INTO checklist.projects
         (id, revision, name, key_prefix, agent_rule_changes, policy_revision, taxonomy_revision,
          settings_revision, context_revision, closed_days, next_ticket_number, next_epic_number,
          next_triage_number, created_at)
         SELECT id, 1, name, 'SC', 'owner_only', 1, 1, 1, 1, 30, 1, 1, 1, now()
         FROM unnest($1::text[], $2::text[]) AS s(id, name)",
    )
    .bind(ids)
    .bind(names)
    .execute(&fixture.pool)
    .await
    .unwrap();

    for sql in [
        "INSERT INTO checklist.project_work_fences SELECT id FROM unnest($1::text[]) id",
        "INSERT INTO checklist.project_removal_fences (project_id) SELECT id FROM unnest($1::text[]) id",
        "INSERT INTO checklist.epics (project_id, id, key, revision, name)
         SELECT id, 'epic', 'SC-E1', 1, 'Main' FROM unnest($1::text[]) id",
        "INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order)
         SELECT id, 'queued', 1, 'Queued', 'queued', 1 FROM unnest($1::text[]) id",
    ] {
        sqlx::query(sql)
            .bind(ids)
            .execute(&fixture.pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.project_grants (project_id, issuer_id, generation, capabilities)
         SELECT id, $2, 1, '[]' FROM unnest($1::text[]) id ON CONFLICT DO NOTHING",
    )
    .bind(ids)
    .bind(OWNER_ID)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

pub(crate) async fn seed_parity_fixture(fixture: &Fixture) {
    insert_project(fixture, PROJ_ALPHA, "Alpha", "AL", false).await;
    insert_project(fixture, PROJ_BETA, "Beta", "BE", false).await;
    insert_project(fixture, PROJ_HIDDEN, "Hidden", "HI", false).await;
    insert_project(fixture, PROJ_ARCHIVED, "Archived", "AR", false).await;
    sqlx::raw_sql(include_str!("parity.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
}

pub(crate) async fn insert_open_ticket(
    fixture: &Fixture,
    project: &str,
    id: &str,
    key: &str,
    status: &str,
    title: &str,
) {
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id, id, key, revision, epic_id, status_id, title, kind, readiness,
          archived, trashed, sort_order, created_at, updated_at)
         VALUES ($1, $2, $3, 1, 'epic', $4, $5, 'work', 'ready', false, false, 1, now(), now())",
    )
    .bind(project)
    .bind(id)
    .bind(key)
    .bind(status)
    .bind(title)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

pub(crate) async fn seed_overview_eligibility_fixture(fixture: &Fixture) {
    sqlx::raw_sql(include_str!("../workspace_projection_parity/overview.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    // Exact cutoff tie at 2026-12-01T00:00:00Z must NOT appear in completed_since (> cutoff).
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id, id, key, revision, epic_id, status_id, title, kind, readiness,
          updated_at, closed_at)
         VALUES ('project-identity', 'tie-done', 'ID-TIE', 1, 'epic', 'done', 'Exact cutoff tie',
                 'work', 'ready', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    // Archived completed ticket newer than cutoff MUST still appear in completed_since.
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id, id, key, revision, epic_id, status_id, title, kind, readiness,
          archived, updated_at, closed_at)
         VALUES ('project-identity', 'archived-done', 'ID-AD', 1, 'epic', 'done', 'Archived done',
                 'work', 'ready', true, '2026-12-06T03:00:00Z', '2026-12-06T03:00:00Z')",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
}

pub(crate) async fn seed_work_health_fixture(fixture: &Fixture) {
    sqlx::raw_sql(include_str!(
        "../workspace_projection_parity/work_health.sql"
    ))
    .execute(&fixture.pool)
    .await
    .unwrap();
}

pub(crate) async fn seed_project_info_fixture(fixture: &Fixture) {
    insert_project(fixture, PROJ_ALPHA, "Alpha Info", "AL", false).await;
    insert_project(fixture, PROJ_ARCHIVED, "Archived Info", "AR", true).await;
    let details = json!({
        "brief": "Keep shared reads on one contract.",
        "icon": "moon.stars",
        "origin": "human_ui",
        "pinned_decisions": [{"id": "pin-1", "body": "Never bypass server authority."}],
        "default_view": {"group_by": "epic", "order_by": "priority"},
        "archive_storage": checklist_domain::retention_records::ArchivePolicy::default(),
        "policy": {
            "required_gates": ["review", "human_approval"],
            "task_kind_overrides": [{
                "kind": "asset",
                "required_gates": ["human_approval"],
                "allow_human_decision_evidence": true
            }]
        }
    });
    sqlx::query(
        "UPDATE checklist.projects
         SET closed_days = 15, closed_purge_enabled = true, done_evidence_enabled = true,
             details = $2
         WHERE id = $1",
    )
    .bind(PROJ_ALPHA)
    .bind(details)
    .execute(&fixture.pool)
    .await
    .unwrap();
    seed_owner_workspace_binding(fixture, PROJ_ALPHA).await;
}

async fn seed_owner_workspace_binding(fixture: &Fixture, project: &str) {
    sqlx::query(
        "INSERT INTO checklist.issuer_bindings (id, principal, kind, generation, created_at)
         VALUES ('mach-info', 'machine-principal', 'machine', 1, now())",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.issuer_keys
         (issuer_id, generation, purpose, public_key, fingerprint)
         VALUES ('mach-info', 1, 'machine_attestation',
                 decode('04' || repeat('11', 64), 'hex'), decode(repeat('22', 32), 'hex'))",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.project_grants (project_id, issuer_id, generation, capabilities)
         VALUES ($1, 'mach-info', 1, '{}')",
    )
    .bind(project)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let proof_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.owner_proofs
         (challenge_id, device_id, device_generation, principal, command_id, action, project_id,
          incarnation, payload_digest, key_fingerprint, signature, signed_envelope, admitted_at)
         SELECT $1, $2, 1, $3, $4, 'project_workspace_bind', $5, i.incarnation,
                decode(repeat('aa', 32), 'hex'), decode(repeat('bb', 32), 'hex'),
                decode(repeat('cc', 64), 'hex'), '{}'::jsonb, now()
         FROM checklist.installation i",
    )
    .bind(proof_id)
    .bind(OWNER_ID)
    .bind(OWNER_PRINCIPAL)
    .bind(Uuid::new_v4())
    .bind(project)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.owner_workspaces
         (project_id, revision, machine_id, machine_generation, machine_grant_generation,
          root_ref, root_fingerprint, label, incarnation, authority_epoch, owner_proof_id)
         SELECT $1, 1, 'mach-info', 1, 1, $2, decode(repeat('33', 32), 'hex'),
                'Alpha Desktop Workspace', i.incarnation, i.authority_epoch, $3
         FROM checklist.installation i",
    )
    .bind(project)
    .bind(Uuid::new_v4())
    .bind(proof_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
}
