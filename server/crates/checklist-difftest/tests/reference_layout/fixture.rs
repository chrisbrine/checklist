//! CL-712 oracle workloads: named edge cases, then deterministic random documents.
use crate::oracle::{
    Coverage, assert_detects_lost_edge, assert_layouts_match, assert_rejected,
    assert_unproven_blocks, exec, open,
};
use sqlx::PgPool;

pub(crate) const SEED: &str = r#"
INSERT INTO checklist.projects (id, revision, name, key_prefix, agent_rule_changes, policy_revision,
    taxonomy_revision, settings_revision, context_revision, closed_days, next_ticket_number,
    next_epic_number, next_triage_number, details)
VALUES ('proj-a', 1, 'Alpha', 'PA', 'allowed', 1, 1, 1, 1, 30, 1, 1, 1, '{"brief":"names same-id"}'),
       ('proj-b', 1, 'Beta', 'PB', 'allowed', 1, 1, 1, 1, 30, 1, 1, 1, '{}');
INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order)
VALUES ('proj-a', 'st-a', 1, 'Queued', 'queued', 1), ('proj-b', 'st-b', 1, 'Queued', 'queued', 1);
INSERT INTO checklist.epics (project_id, id, key, revision, name)
VALUES ('proj-a', 'e-1', 'PA-E1', 1, 'Epic'), ('proj-b', 'e-1', 'PB-E1', 1, 'Epic'),
       ('proj-a', 'same-id', 'PA-E2', 1, 'Same');
INSERT INTO checklist.tickets (project_id, id, key, revision, epic_id, status_id, title, brief, kind,
    readiness, priority, sort_order, created_at, updated_at, details)
VALUES ('proj-a', 't-1', 'PA-1', 1, 'e-1', 'st-a', 'names e-1', 'brief', 'work', 'ready', 'high', 1,
        '2026-12-19T00:00:00Z', '2026-12-19T00:00:00Z', '{"refs":["e-1","same-id","PB-E1"]}'),
       ('proj-b', 't-1', 'PB-1', 1, 'e-1', 'st-b', 'names e-1', 'brief', 'work', 'ready', 'high', 1,
        '2026-12-19T00:00:00Z', '2026-12-19T00:00:00Z', '{"refs":["e-1"]}'),
       ('proj-a', 'same-id', 'PA-2', 1, 'e-1', 'st-a', 'same-id', 'brief', 'work', 'ready', 'high', 2,
        '2026-12-19T00:00:00Z', '2026-12-19T00:00:00Z', '{}');"#;

/// Identical IDs across projects and record families, null scope, and
/// arbitrary keys and values at the 512-byte boundary and in both normal forms.
pub(crate) const ARBITRARY: &str = r#"
INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details) VALUES
 ('same-id', 'proj-a', 'note', 1, 'open', jsonb_build_object(
    e'é', e'é', e'é', 'e-1', 'key with spaces', 'value "quoted" \ slash',
    '', 'empty key', 'empty value', '', repeat('k', 512), repeat('v', 512),
    repeat('K', 513), repeat('V', 513), 'same-id', 'same-id', 'number', 42, 'numeric', '42',
    'flag', true, 'nothing', null, 'uuid', '00000000-0000-4000-8000-0000000000aa',
    'nested', jsonb_build_object('t-1', jsonb_build_array('e-1', 'PA-1',
        jsonb_build_object('deep', e'\U0001F525', 'id', 'proj-b'))))),
 ('wf-null', NULL, 'note', 1, 'open', '{"scope":"none","e-1":"PB-E1","shared-id":"t-1"}');
INSERT INTO checklist.media_records (id, project_id, revision, family, state, details)
VALUES ('same-id', 'proj-a', 1, 'media_round', 'open', '{"same-id":"e-1","t-1":"PA-1"}');
INSERT INTO checklist.event_ids (id, seq, occurred_at) VALUES
 ('same-id', 1, '2026-12-19T00:00:01Z'), ('ev-null', 2, '2026-12-19T00:00:02Z'),
 ('ev-b', 3, '2026-12-19T00:00:03Z');
INSERT INTO checklist.events (seq, occurred_at, id, project_id, entity_id, actor, kind, visibility, payload) VALUES
 (1, '2026-12-19T00:00:01Z', 'same-id', 'proj-a', 't-1', 'owner', 'ticket_edited', 'project',
  '{"task_id":"t-1","epic_id":"e-1"}'),
 (2, '2026-12-19T00:00:02Z', 'ev-null', NULL, NULL, 'system', 'note', 'owner', '{"e-1":"same-id"}'),
 (3, '2026-12-19T00:00:03Z', 'ev-b', 'proj-b', 'e-1', 'agent', 'group_edited', 'project',
  '{"epic_id":"e-1","x":"PB-E1"}');"#;

const UPDATES: [(&str, &str); 6] = [
    ("token-change", "UPDATE checklist.tickets SET title = 'now names PB-1', details = '{\"refs\":[\"PB-1\"]}' WHERE project_id = 'proj-a' AND id = 't-1'"),
    ("no-op-shape", "UPDATE checklist.tickets SET sort_order = 9, revision = 2 WHERE project_id = 'proj-a' AND id = 't-1'"),
    ("null-to-a", "UPDATE checklist.workflow_records SET project_id = 'proj-a' WHERE id = 'wf-null'"),
    ("a-to-b", "UPDATE checklist.workflow_records SET project_id = 'proj-b' WHERE id = 'wf-null'"),
    ("b-to-null", "UPDATE checklist.workflow_records SET project_id = NULL WHERE id = 'wf-null'"),
    ("source-id-change", "INSERT INTO checklist.epics (project_id, id, key, revision, name) VALUES ('proj-a', 'e-move', 'PA-E3', 1, 'Move');
      UPDATE checklist.epics SET id = 'e-moved' WHERE project_id = 'proj-a' AND id = 'e-move'"),
];

/// Oversized and invalid detached documents become unproven sources.
const UNPROVEN: &str = r#"
INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details)
VALUES ('wf-big', 'proj-a', 'note', 1, 'open', jsonb_build_object('big', repeat('z', 2000100)));
INSERT INTO checklist.payloads (id, bytes, part_count, sha256)
VALUES ('00000000-0000-4000-8000-000000000001', 10, 1, decode(repeat('00', 32), 'hex'));
UPDATE checklist.workflow_records SET payload_id = '00000000-0000-4000-8000-000000000001' WHERE id = 'same-id';
INSERT INTO checklist.event_ids (id, seq, occurred_at) VALUES ('ev-big', 4, '2026-12-19T00:00:04Z');
INSERT INTO checklist.events (seq, occurred_at, id, project_id, entity_id, actor, kind, visibility, payload)
VALUES (4, '2026-12-19T00:00:04Z', 'ev-big', 'proj-a', 't-1', 'owner', 'note', 'project',
        jsonb_build_object('t-1', repeat('q', 2000100)));"#;

const RECOVER: &str = r#"
INSERT INTO checklist.payloads (id, bytes, part_count, sha256)
SELECT '00000000-0000-4000-8000-000000000002', octet_length(body), 1, sha256(body)
FROM (SELECT '{"chunk":"e-1","extra":"PB-E1"}'::bytea AS body) b;
INSERT INTO checklist.payload_parts (payload_id, ordinal, data)
VALUES ('00000000-0000-4000-8000-000000000002', 0, '{"chunk":"e-1","extra":"PB-E1"}'::bytea);
UPDATE checklist.workflow_records SET payload_id = '00000000-0000-4000-8000-000000000002' WHERE id = 'same-id';
UPDATE checklist.workflow_records SET details = '{"small":"ok"}' WHERE id = 'wf-big';"#;

const RETIRED: &str = r#"
INSERT INTO checklist.retired_epic_targets (target) VALUES ('retired-xyz');
INSERT INTO checklist.event_ids (id, seq, occurred_at) VALUES ('ev-del', 5, '2026-12-19T00:00:05Z');
INSERT INTO checklist.events (seq, occurred_at, id, project_id, entity_id, actor, kind, visibility, payload)
VALUES (5, '2026-12-19T00:00:05Z', 'ev-del', 'proj-a', 'proj-a', 'owner', 'epic_deleted', 'owner',
        '{"deleted":true,"epic_id":"retired-xyz","extra":"ok"}');"#;

const DELETES: &str = r#"
DELETE FROM checklist.retired_epic_targets WHERE target = 'retired-xyz';
DELETE FROM checklist.workflow_records WHERE id IN ('wf-null', 'wf-big');
DELETE FROM checklist.events WHERE id IN ('ev-null', 'ev-big');
DELETE FROM checklist.tickets WHERE project_id = 'proj-b' AND id = 't-1';"#;

/// CL-776: an Epic-shaped history (one entity, many events naming shared keys) next to
/// events in the other scopes, including an unproven one, then one statement that deletes
/// them across all three scopes, as the set-based statement trigger sees it.
const HISTORY: &str = r#"
INSERT INTO checklist.event_ids (id, seq, occurred_at)
SELECT 'eh-' || g, 1000 + g, '2026-12-19T02:00:00Z'::timestamptz + g * interval '1 second'
FROM generate_series(1, 240) g;
INSERT INTO checklist.events (seq, occurred_at, id, project_id, entity_id, actor, kind, visibility, payload)
SELECT 1000 + g, '2026-12-19T02:00:00Z'::timestamptz + g * interval '1 second', 'eh-' || g,
       CASE WHEN g <= 200 THEN 'proj-a' WHEN g <= 220 THEN 'proj-b' END,
       CASE WHEN g <= 200 THEN 'e-hist' ELSE 'e-1' END, 'agent', 'group_edited', 'project',
       CASE WHEN g = 7 THEN jsonb_build_object('big', repeat('h', 2000100))
            ELSE jsonb_build_object('epic_id', 'e-hist', 'names', jsonb_build_array('e-1', 'same-id', 'eh-' || g % 5))
       END
FROM generate_series(1, 240) g;"#;

const HISTORY_DELETE: &str = "DELETE FROM checklist.events
    WHERE id LIKE 'eh-%' AND (entity_id = 'e-hist' OR id IN ('eh-205', 'eh-230', 'eh-233'))";

/// The named deletes, then the Epic-shaped history deleted across all three scopes in one
/// statement, which removes 202 indexed sources and the unproven one (CL-776).
async fn deletes(pool: &PgPool) {
    run_step(pool, "deletes", DELETES).await;
    let history = run_step(pool, "epic-history", HISTORY).await;
    let deleted = run_step(pool, "epic-history-delete", HISTORY_DELETE).await;
    let removed = (
        history.unproven - deleted.unproven,
        history.sources - deleted.sources,
    );
    assert_eq!(removed, (1, 202), "{history:?} {deleted:?}");
}

async fn run_step(pool: &PgPool, step: &str, sql: &str) -> Coverage {
    exec(pool, sql).await;
    assert_layouts_match(pool, step).await
}

async fn retired_targets(pool: &PgPool) {
    run_step(pool, "retired-target-masked-event", RETIRED).await;
    let names = "UPDATE checklist.tickets SET title = 'retired-xyz' WHERE project_id = 'proj-a' AND id = 't-1'";
    let oversized = "UPDATE checklist.tickets SET brief = repeat('q', 2000100) WHERE project_id = 'proj-a' AND id = 't-1'";
    assert_rejected(pool, names, "23503").await;
    assert_rejected(pool, oversized, "23503").await;
    assert_layouts_match(pool, "retired-target-refusals").await;
}

pub(crate) async fn edge_cases() {
    let pool = open().await;
    run_step(&pool, "seed", SEED).await;
    run_step(&pool, "arbitrary-json-and-scopes", ARBITRARY).await;
    for (step, sql) in UPDATES {
        run_step(&pool, step, sql).await;
    }
    let unproven = run_step(&pool, "unproven-sources", UNPROVEN).await;
    assert_eq!(unproven.unproven, 3, "{unproven:?}");
    assert_unproven_blocks(&pool, "ev-big", "wf-big").await;
    run_step(&pool, "unproven-recovery", RECOVER).await;
    retired_targets(&pool).await;
    let last = assert_layouts_match(&pool, "before-deletes").await;
    assert!(last.edges > 100 && last.blocking_decisions > 50, "{last:?}");
    deletes(&pool).await;
    assert_detects_lost_edge(&pool).await;
}

pub(crate) const RANDOM_INSERTS: &str = r#"
SELECT setseed(0.712);
INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details)
SELECT 'wr-' || g, (ARRAY['proj-a', 'proj-b', NULL])[1 + g % 3], 'note', 1, 'open', refproto.random_doc(2)
FROM generate_series(1, 300) g;
INSERT INTO checklist.event_ids (id, seq, occurred_at)
SELECT 'er-' || g, 100 + g, '2026-12-19T01:00:00Z'::timestamptz + g * interval '1 second' FROM generate_series(1, 150) g;
INSERT INTO checklist.events (seq, occurred_at, id, project_id, entity_id, actor, kind, visibility, payload)
SELECT 100 + g, '2026-12-19T01:00:00Z'::timestamptz + g * interval '1 second', 'er-' || g,
       (ARRAY['proj-a', 'proj-b', NULL])[1 + g % 3], 'e-' || g % 7, 'agent', 'note', 'project',
       refproto.random_doc(2)
FROM generate_series(1, 150) g;"#;

pub(crate) const RANDOM_CHURN: &str = r#"
SELECT setseed(0.1712);
UPDATE checklist.workflow_records SET details = refproto.random_doc(2) WHERE id LIKE 'wr-%' AND random() < 0.4;
UPDATE checklist.workflow_records SET project_id = (ARRAY['proj-a', 'proj-b', NULL])[1 + floor(random() * 3)::int]
WHERE id LIKE 'wr-%' AND random() < 0.2;
UPDATE checklist.workflow_records SET state = 'closed', revision = revision + 1 WHERE id LIKE 'wr-%' AND random() < 0.3;
DELETE FROM checklist.workflow_records WHERE id LIKE 'wr-%' AND random() < 0.15;
DELETE FROM checklist.events WHERE id LIKE 'er-%' AND random() < 0.2;"#;

pub(crate) async fn random_documents() {
    let pool = open().await;
    run_step(&pool, "random-seed", SEED).await;
    run_step(&pool, "random-inserts", RANDOM_INSERTS).await;
    for round in 1..=3 {
        run_step(&pool, &format!("random-churn-{round}"), RANDOM_CHURN).await;
    }
    let last = assert_layouts_match(&pool, "random-final").await;
    assert!(last.sources > 200 && last.probes > 500, "{last:?}");
}
