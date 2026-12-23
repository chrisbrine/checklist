//! CL-682 fixtures: a due closed ticket with history that a purge scrubs,
//! shared by the purge tests and the opt-in purge measurement.

use super::identity_fixture::{Fixture, OWNER_PRINCIPAL, PROJECT};
use super::support::init_fixture;
use checklist_domain::retention_records::ClosedPolicy;
use checklist_store_retention::retention_records as retention;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) const TICKET: &str = "aged-purge";
pub(crate) const NOTE: &str = "aged-note";
/// Days since the ticket and its history changed; the policy keeps 3.
const AGED: i32 = 10;

/// A due closed ticket with one note, a receipt and an event naming each.
pub(crate) async fn aged_fixture() -> Fixture {
    let f = init_fixture().await;
    let mut tx = f.pool.begin().await.unwrap();
    let policy = ClosedPolicy {
        closed_days: 3,
        closed_purge_enabled: true,
        done_evidence_enabled: false,
    };
    retention::save_closed_policy(&mut tx, PROJECT, policy)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    aged_ticket(&f.pool, TICKET, NOTE, 30).await;
    receipt(&f.pool, "named-receipt", json!({"task_id": TICKET}), false).await;
    event(&f.pool, PROJECT, None, json!({"note": NOTE})).await;
    f
}

/// A ticket closed `AGED` days ago, key `RT-<number>`, with one note.
pub(crate) async fn aged_ticket(pool: &PgPool, ticket: &str, note: &str, number: i32) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
             created_at,updated_at,closed_at,close_activity_at)
         SELECT $1,$2,'RT-'||$3::int,1,'epic','done','Synthetic','ready',at,at,at,at
         FROM (SELECT clock_timestamp()-$4*interval '24 hours' AS at) aged",
    )
    .bind(PROJECT)
    .bind(ticket)
    .bind(number)
    .bind(AGED)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,
             effective_audience,body,created_at)
         VALUES ($1,$2,1,$3,'fixture','system','historical','note','all','fixture note',
                 clock_timestamp()-$4*interval '24 hours')",
    )
    .bind(PROJECT)
    .bind(note)
    .bind(ticket)
    .bind(AGED)
    .execute(pool)
    .await
    .unwrap();
}

/// A terminal receipt whose result is `result`.
pub(crate) async fn receipt(pool: &PgPool, id: &str, result: Value, protected: bool) {
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,legacy_digest,state,
             result,semantic_committed,protected_refcount)
         VALUES ($1,$2,$3,'task_get','hash','succeeded',$4,true,$5::int)",
    )
    .bind(OWNER_PRINCIPAL)
    .bind(id)
    .bind(PROJECT)
    .bind(result)
    .bind(protected)
    .execute(pool)
    .await
    .unwrap();
}

/// An event dated before the policy horizon, so it keeps the ticket due.
pub(crate) async fn event(pool: &PgPool, project: &str, entity: Option<&str>, payload: Value) {
    sqlx::query(
        "WITH clock AS (
            UPDATE checklist.installation SET event_head=event_head+1
            RETURNING event_head,statement_timestamp()-$5*interval '24 hours' AS at
         ), keys AS (
            INSERT INTO checklist.event_ids(id,seq,occurred_at)
            SELECT $1,event_head,at FROM clock RETURNING *
         )
         INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,entity_kind,
             visibility,payload)
         SELECT id,seq,occurred_at,$2,$3,'fixture','fixture_event','task','project',$4 FROM keys",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(project)
    .bind(entity)
    .bind(payload)
    .bind(AGED)
    .execute(pool)
    .await
    .unwrap();
}

/// `count` project events that name nothing, analyzed like a live store.
pub(crate) async fn unrelated_events(pool: &PgPool, count: i64) {
    sqlx::query(include_str!("purge_measure_events.sql"))
        .bind(PROJECT)
        .bind(count)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "ANALYZE checklist.events, checklist.event_ids, checklist.epic_ref_targets,
         checklist.epic_ref_sources, checklist.epic_ref_edges, checklist.epic_ref_shapes,
         checklist.epic_ref_shape_keys",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// Terminal receipts `from..=to` whose results name other tickets.
pub(crate) async fn bulk_receipts(pool: &PgPool, from: i64, to: i64) {
    sqlx::query(include_str!("purge_measure_receipts.sql"))
        .bind(OWNER_PRINCIPAL)
        .bind(PROJECT)
        .bind(from)
        .bind(to)
        .execute(pool)
        .await
        .unwrap();
}
