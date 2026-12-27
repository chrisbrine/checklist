//! Realistic PostgreSQL fixtures covering Agents work-view, Received, and Activity boundaries.

use crate::{
    fixtures::{Fixture, OTHER_PROJECT, OWNER_ID, PROJECT},
    helpers::{
        ARCHIVED_PROJECT, HIDDEN_PAYLOAD_MARKER, PRIVATE_CONV_MARKER, PRIVATE_EVENT_MARKER,
        PRIVATE_PATH_MARKER,
    },
};
use checklist_store_events::{EventDraft, publish_transaction};
use serde_json::json;
use uuid::Uuid;

pub(crate) const MACHINE_VERIFIED: &str = "machine-verified-905";
pub(crate) const MACHINE_REPORTED: &str = "machine-reported-905";
pub(crate) const MACHINE_REVOKED: &str = "machine-revoked-905";

pub(crate) async fn seed_all(f: &Fixture) {
    seed_archived_project(f).await;
    seed_statuses_and_tickets(f).await;
    seed_machines_and_sessions(f).await;
    seed_work_and_roles(f).await;
    seed_received(f).await;
    seed_activity_events(f).await;
}

async fn seed_archived_project(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.projects (
            id, revision, name, key_prefix, agent_rule_changes, policy_revision,
            taxonomy_revision, settings_revision, context_revision, closed_days,
            next_ticket_number, next_epic_number, next_triage_number, archived
        ) VALUES ($1, 1, 'Archived People', 'AP', 'owner_only', 1, 1, 1, 1, 30, 1, 1, 1, true)",
    )
    .bind(ARCHIVED_PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    for sql in [
        "INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)",
        "INSERT INTO checklist.project_work_fences (project_id) VALUES ($1)",
        "INSERT INTO checklist.epics (project_id, id, key, revision, name)
         VALUES ($1, 'epic', 'AP-E1', 1, 'Archived Epic') ON CONFLICT (project_id, id) DO NOTHING",
    ] {
        sqlx::query(sql)
            .bind(ARCHIVED_PROJECT)
            .execute(&f.pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.project_grants (project_id, issuer_id, generation, capabilities)
         VALUES ($1, $2, 1, '[]')",
    )
    .bind(ARCHIVED_PROJECT)
    .bind(OWNER_ID)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_statuses_and_tickets(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order)
         SELECT p.id, s.id, 1, s.name, s.cat, s.ord
         FROM checklist.projects p
         CROSS JOIN (VALUES
             ('active', 'In Progress', 'active', 2),
             ('review', 'Review', 'review', 3),
             ('done', 'Done', 'done', 4),
             ('canceled', 'Canceled', 'canceled', 5)
         ) AS s(id, name, cat, ord)
         ON CONFLICT (project_id, id) DO NOTHING;
         INSERT INTO checklist.triages (project_id, id, key, revision, name)
         VALUES ('project-identity', 'triage-main', 'ID-T1', 1, 'Shared Workspace Round');",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets
            (project_id, id, key, revision, epic_id, status_id, title, readiness, trashed)
         VALUES
            ('project-identity', 'task-impl', 'ID-10', 1, 'epic', 'active', 'Implement people reads', 'ready', false),
            ('project-identity', 'task-rev', 'ID-11', 1, 'epic', 'review', 'Review people reads', 'ready', false),
            ('project-identity', 'task-done', 'ID-12', 1, 'epic', 'done', 'Done work', 'ready', false),
            ('project-identity', 'task-trashed', 'ID-13', 1, 'epic', 'active', 'Trashed secret', 'ready', true),
            ('project-identity', 'task-stale-gen', 'ID-14', 1, 'epic', 'active', 'Stale gen claim', 'ready', false),
            ('project-identity', 'task-stale-epoch', 'ID-15', 1, 'epic', 'active', 'Stale epoch claim', 'ready', false),
            ($1, 'task-arch', 'AP-1', 1, 'epic', 'active', 'Archived ticket', 'ready', false)",
    )
    .bind(ARCHIVED_PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_machines_and_sessions(f: &Fixture) {
    let host_reported = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.roster_physical_hosts (computer_id, name, platform)
         VALUES ($1, 'Nalgrove Worker', 'linux')",
    )
    .bind(host_reported)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.issuer_bindings
            (id, principal, kind, generation, display_label, created_at, revoked_at)
         VALUES
            ($1, $1, 'machine', 1, 'Verified Mac', now(), NULL),
            ($2, $2, 'machine', 1, 'Reported Label', now(), NULL),
            ($3, $3, 'machine', 1, 'Revoked Host', now(), now())",
    )
    .bind(MACHINE_VERIFIED)
    .bind(MACHINE_REPORTED)
    .bind(MACHINE_REVOKED)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.identity_machines (issuer_id, providers, physical_host_id)
         VALUES ($1, '[\"codex\"]'::jsonb, NULL),
                ($2, '[\"claude\"]'::jsonb, $4),
                ($3, '[\"codex\"]'::jsonb, NULL)",
    )
    .bind(MACHINE_VERIFIED)
    .bind(MACHINE_REPORTED)
    .bind(MACHINE_REVOKED)
    .bind(host_reported)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.workspace_grants
            (id, project_id, machine_id, revision, root_ref, root_fingerprint, binding_scope, permission)
         VALUES
            ('wg-ver', 'project-identity', $1, 1, $4, decode(repeat('11', 32), 'hex'), 'codex_host', 'write'),
            ('wg-rep', 'project-identity', $2, 1, $4, decode(repeat('22', 32), 'hex'), 'claude_container', 'write'),
            ('wg-rev', 'project-identity', $3, 1, $4, decode(repeat('33', 32), 'hex'), 'codex_host', 'write')",
    )
    .bind(MACHINE_VERIFIED)
    .bind(MACHINE_REPORTED)
    .bind(MACHINE_REVOKED)
    .bind(PRIVATE_PATH_MARKER)
    .execute(&f.pool)
    .await
    .unwrap();
    seed_session_issuers_and_rows(f).await;
    seed_broker_and_memberships(f).await;
}

async fn seed_session_issuers_and_rows(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.issuer_bindings (id, principal, kind, generation, created_at, revoked_at)
         VALUES
             ('sess-working', 'sess-working', 'agent_session', 1, now(), NULL),
             ('sess-orch', 'sess-orch', 'agent_session', 1, now(), NULL),
             ('sess-recent', 'sess-recent', 'agent_session', 1, now(), NULL),
             ('sess-quiet', 'sess-quiet', 'agent_session', 1, now(), NULL),
             ('sess-ended', 'sess-ended', 'agent_session', 1, now(), NULL),
             ('sess-closed', 'sess-closed', 'agent_session', 1, now(), NULL),
             ('sess-revoked', 'sess-revoked', 'agent_session', 1, now(), now()),
             ('sess-fenced', 'sess-fenced', 'agent_session', 1, now(), NULL),
             ('sess-unlinked', 'sess-unlinked', 'agent_session', 1, now(), NULL),
             ('sess-rev-host', 'sess-rev-host', 'agent_session', 1, now(), NULL),
             ('sess-other', 'sess-other', 'agent_session', 1, now(), NULL),
             ('sess-arch', 'sess-arch', 'agent_session', 1, now(), NULL);",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.sessions (
            id, revision, principal, machine_id, provider, native_conversation_id,
            authorization_generation, state, last_seen, ended_at, details
        ) VALUES
            ('sess-working', 1, 'sess-working', $1, 'codex', $4, 1, 'active', now() - interval '180 minutes', NULL,
             jsonb_build_object('label', 'Worker One', 'role', 'worker', 'path', $5)),
            ('sess-orch', 1, 'sess-orch', $1, 'claude', NULL, 1, 'active', now() - interval '240 minutes', NULL,
             '{\"label\": \"Lead Orch\", \"role\": \"orchestrator\"}'),
            ('sess-recent', 1, 'sess-recent', $2, 'claude', NULL, 1, 'active', now() - interval '119 minutes', NULL,
             '{\"label\": \"Recent Container\"}'),
            ('sess-quiet', 1, 'sess-quiet', $1, 'codex', NULL, 1, 'active', now() - interval '121 minutes', NULL,
             '{\"label\": \"Quiet Worker\"}'),
            ('sess-ended', 1, 'sess-ended', $1, 'codex', NULL, 1, 'ended', now() - interval '1 minute', now(),
             '{\"label\": \"Ended Worker\"}'),
            ('sess-closed', 1, 'sess-closed', $1, 'codex', NULL, 1, 'closed', now() - interval '1 minute', NULL,
             '{\"label\": \"Closed Worker\"}'),
            ('sess-revoked', 1, 'sess-revoked', $1, 'codex', NULL, 1, 'active', now() - interval '1 minute', NULL,
             '{\"label\": \"Revoked Worker\"}'),
            ('sess-fenced', 1, 'sess-fenced', $1, 'codex', NULL, 1, 'active', now() - interval '5 minutes', NULL,
             '{\"label\": \"Fenced Worker\"}'),
            ('sess-unlinked', 1, 'sess-unlinked', NULL, 'gemini', NULL, 1, 'active', now() - interval '5 minutes', NULL,
             '{\"label\": \"Unlinked Worker\"}'),
            ('sess-rev-host', 1, 'sess-rev-host', $3, 'codex', NULL, 1, 'active', now() - interval '5 minutes', NULL,
             '{\"label\": \"Orphaned By Revoked Host\"}'),
            ('sess-other', 1, 'sess-other', $2, 'codex', NULL, 1, 'active', now() - interval '5 minutes', NULL,
             '{\"label\": \"Other Project Worker\"}'),
            ('sess-arch', 1, 'sess-arch', $2, 'codex', NULL, 1, 'active', now() - interval '5 minutes', NULL,
             '{\"label\": \"Archived Project Worker\"}')",
    )
    .bind(MACHINE_VERIFIED)
    .bind(MACHINE_REPORTED)
    .bind(MACHINE_REVOKED)
    .bind(PRIVATE_CONV_MARKER)
    .bind(PRIVATE_PATH_MARKER)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_broker_and_memberships(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.identity_broker_sessions
            (session_id, machine_generation, workspace_id, workspace_revision, machine_grant_generation, attestation)
         VALUES
            ('sess-working', 1, 'wg-ver', 1, 1, jsonb_build_object('binding_scope', 'codex_host', 'root_ref', $1)),
            ('sess-orch', 1, 'wg-ver', 1, 1, '{\"binding_scope\": \"claude_host\"}'),
            ('sess-recent', 1, 'wg-rep', 1, 1, '{\"binding_scope\": \"claude_container\"}'),
            ('sess-quiet', 1, 'wg-ver', 1, 1, '{\"binding_scope\": \"codex_host\"}'),
            ('sess-ended', 1, 'wg-ver', 1, 1, '{\"binding_scope\": \"codex_host\"}'),
            ('sess-closed', 1, 'wg-ver', 1, 1, '{\"binding_scope\": \"codex_host\"}'),
            ('sess-revoked', 1, 'wg-ver', 1, 1, '{\"binding_scope\": \"codex_host\"}'),
            ('sess-fenced', 1, 'wg-ver', 1, 1, '{\"binding_scope\": \"codex_host\"}'),
            ('sess-rev-host', 1, 'wg-rev', 1, 1, '{\"binding_scope\": \"codex_host\"}'),
            ('sess-other', 1, 'wg-rep', 1, 1, '{\"binding_scope\": \"claude_container\"}'),
            ('sess-arch', 1, 'wg-rep', 1, 1, '{\"binding_scope\": \"claude_container\"}')",
    )
    .bind(PRIVATE_PATH_MARKER)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.session_projects (project_id, session_id, generation, status, inbox_ordinal)
         VALUES
            ('project-identity', 'sess-working', 1, 'active', 0),
            ('project-identity', 'sess-orch', 1, 'active', 0),
            ('project-identity', 'sess-recent', 1, 'active', 0),
            ('project-identity', 'sess-quiet', 1, 'active', 0),
            ('project-identity', 'sess-ended', 1, 'active', 0),
            ('project-identity', 'sess-closed', 1, 'active', 0),
            ('project-identity', 'sess-revoked', 1, 'active', 0),
            ('project-identity', 'sess-fenced', 1, 'fenced', 0),
            ('project-identity', 'sess-unlinked', 1, 'active', 0),
            ('project-identity', 'sess-rev-host', 1, 'active', 0),
            ('other-project', 'sess-other', 1, 'active', 0),
            ($1, 'sess-arch', 1, 'active', 0)",
    )
    .bind(ARCHIVED_PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_work_and_roles(f: &Fixture) {
    let sql = "
        INSERT INTO checklist.attempts (
            project_id, id, revision, task_id, session_id, principal, phase, state,
            authorization_generation, started_at, authority_incarnation, authority_epoch
        )
        SELECT 'project-identity', a.id, 1, a.task_id, a.session_id, a.session_id,
               a.phase, 'active', a.gen, now() - make_interval(mins => a.mins),
               CASE WHEN a.bad_inc THEN '99999999-9999-9999-9999-999999999999'::uuid ELSE x.incarnation END,
               x.authority_epoch
        FROM checklist.installation x
        CROSS JOIN (VALUES
            ('att-impl', 'task-impl', 'sess-working', 'implementation', 1, 30, false),
            ('att-rev', 'task-rev', 'sess-working', 'review', 1, 20, false),
            ('att-done', 'task-done', 'sess-working', 'implementation', 1, 15, false),
            ('att-trashed', 'task-trashed', 'sess-working', 'implementation', 1, 10, false),
            ('att-stale-gen', 'task-stale-gen', 'sess-working', 'implementation', 2, 10, false),
            ('att-stale-epoch', 'task-stale-epoch', 'sess-working', 'implementation', 1, 10, true),
            ('att-unlinked', 'ticket-one', 'sess-unlinked', 'implementation', 1, 12, false)
        ) AS a(id, task_id, session_id, phase, gen, mins, bad_inc);
        UPDATE checklist.tickets SET created_at = now() + interval '1 day'
        WHERE project_id = 'project-identity' AND id = 'ticket-two';
        UPDATE checklist.tickets SET active_attempt_id = CASE id
            WHEN 'task-impl' THEN 'att-impl'
            WHEN 'task-rev' THEN 'att-rev'
            WHEN 'task-done' THEN 'att-done'
            WHEN 'task-trashed' THEN 'att-trashed'
            WHEN 'task-stale-gen' THEN 'att-stale-gen'
            WHEN 'task-stale-epoch' THEN 'att-stale-epoch'
            WHEN 'ticket-one' THEN 'att-unlinked'
            ELSE active_attempt_id END
        WHERE project_id = 'project-identity';
        INSERT INTO checklist.triage_orchestrations
            (project_id, id, revision, triage_id, session_id, authorization_generation, state, started_at)
        VALUES ('project-identity', 'orch-1', 1, 'triage-main', 'sess-orch', 1, 'active', now() - interval '40 minutes');
        INSERT INTO checklist.roster_session_roles (session_id, statement)
        VALUES ('sess-working',
            '{\"role\": \"reviewer\", \"note\": \"Checking 1A\", \"stated_at\": \"2026-12-26T12:00:00Z\", \"session_revision\": 9}');
    ";
    sqlx::raw_sql(sql).execute(&f.pool).await.unwrap();
}

async fn seed_received(f: &Fixture) {
    let long_body = format!("{}TAIL_BEYOND_2048", "L".repeat(2048));
    sqlx::query(
        "INSERT INTO checklist.messages (
            project_id, id, revision, task_id, author, author_kind, origin, kind,
            effective_audience, body, created_at, details
        ) VALUES
            ('project-identity', 'msg-repeat', 1, 'task-impl', 'owner', 'owner', 'human_ui', 'note',
             'holder', 'Repeated delivery body', now() - interval '10 minutes',
             '{\"purpose\": \"handoff\", \"action_requested\": \"Verify copy\"}'),
            ('project-identity', 'msg-done', 1, 'task-done', 'system', 'system', 'system', 'note',
             'holder', 'Completed ticket note', now() - interval '9 minutes', '{}'),
            ('project-identity', 'msg-noticket', 1, NULL, 'system', 'system', 'system', 'note',
             'holder', 'General session note', now() - interval '8 minutes', '{}'),
            ('project-identity', 'msg-long', 1, 'task-rev', 'owner', 'owner', 'human_ui', 'note',
             'holder', $1, now() - interval '7 minutes', '{}'),
            ('project-identity', 'msg-trashed', 1, 'task-trashed', 'owner', 'owner', 'human_ui', 'note',
             'holder', $2, now() - interval '6 minutes', '{}')",
    )
    .bind(&long_body)
    .bind(PRIVATE_EVENT_MARKER)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::raw_sql(
        "INSERT INTO checklist.deliveries (
            project_id, id, revision, message_id, recipient_session_id, recipient_generation,
            state, external_outcome, created_at, acknowledged_at
        ) VALUES
            ('project-identity', 'del-1', 1, 'msg-repeat', 'sess-working', 1, 'queued', 'delivered', now() - interval '10 minutes', NULL),
            ('project-identity', 'del-2', 1, 'msg-repeat', 'sess-working', 1, 'acknowledged', 'delivered', now() - interval '9 minutes', now() - interval '8 minutes'),
            ('project-identity', 'del-done', 1, 'msg-done', 'sess-working', 1, 'queued', 'never_dispatched', now() - interval '9 minutes', NULL),
            ('project-identity', 'del-noticket', 1, 'msg-noticket', 'sess-working', 1, 'queued', 'never_dispatched', now() - interval '8 minutes', NULL),
            ('project-identity', 'del-long', 1, 'msg-long', 'sess-working', 1, 'queued', 'never_dispatched', now() - interval '7 minutes', NULL),
            ('project-identity', 'del-trashed', 1, 'msg-trashed', 'sess-working', 1, 'queued', 'never_dispatched', now() - interval '6 minutes', NULL);",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_activity_events(f: &Fixture) {
    let start = format!("Alpha bootstrap{}HiddenTail905", "x".repeat(241));
    let mut events = vec![
        event("task-impl", "ticket_created", &start),
        event("task-impl", "ticket_transitioned", "Moved to Review"),
        event("task-rev", "review_recorded", "Beta passed"),
        event("ticket-two", "pre_creation", "Before creation"),
        event(
            "task-trashed",
            "ticket_updated",
            "Trashed event should hide",
        ),
        event(
            "sess-working",
            "session_enrolled",
            "Owner only session event",
        ),
        event("task-impl", "private_audit", PRIVATE_EVENT_MARKER),
        event("outside", "ticket_updated", "Other project event"),
        event("task-arch", "ticket_archived", "Archived project event"),
    ];
    events[1].visibility = "owner".into();
    events[1].entity_kind = Some("ticket".into());
    events[1].payload["secret"] = json!(HIDDEN_PAYLOAD_MARKER);
    events[5].entity_kind = Some("session".into());
    events[5].visibility = "session".into();
    events[6].visibility = "private".into();
    events[7].project_id = Some(OTHER_PROJECT.into());
    events[8].project_id = Some(ARCHIVED_PROJECT.into());
    let tx = f.pool.begin().await.unwrap();
    publish_transaction(tx, events, false).await.unwrap();
}

pub(crate) fn event(id: &str, kind: &str, reason: &str) -> EventDraft {
    EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(PROJECT.into()),
        entity_id: Some(id.into()),
        actor: "fixture".into(),
        kind: kind.into(),
        entity_kind: Some("task".into()),
        entity_revision: Some(1),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({"reason":reason}),
    }
}
