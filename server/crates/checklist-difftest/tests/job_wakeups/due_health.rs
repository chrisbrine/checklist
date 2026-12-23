//! CL-829: the due work health check runs past old records, finished tickets and one bad record,
//! keeps the state while its notes are withheld and leaves the ticket revision alone.

use super::identity_fixture::{Fixture, PROJECT, native_binding};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_core::Error;
use checklist_store_runtime::activity::{ActivityRequest, AuthorizeActivity, Coverage, health_get};
use checklist_store_runtime::identity::Subject;
use checklist_store_runtime::production::{Health, HealthFailure, HealthNotes};
use serde_json::{Value, json};
use sqlx::PgConnection;

const TICKET: &str = "quiet";
const SETTINGS: &str = r#"{"work_health_settings":
    {"enabled":true,"inactivity_minutes":15,"response_grace_minutes":2}}"#;

struct Reader(Subject);

impl AuthorizeActivity for Reader {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        _: ActivityRequest<'_>,
    ) -> Result<Coverage, Error> {
        Coverage::new(self.0.clone(), vec![(PROJECT.into(), 1)], None)
    }
}

/// The shape that the retired Mac service saved.
fn old_record() -> Value {
    json!({"attention":true,"baseline_at":"2026-12-03T10:00:00Z","observed_at":"2026-12-03T10:20:00Z",
        "next_check_at":"2026-12-03T10:40:00Z","settings_generation":"4","state":"no_response",
        "target":{"kind":"attempt","id":"old-attempt","phase":"implementation",
            "session_id":"old-session","generation":"3"}})
}

struct Due {
    f: Fixture,
    reader: Reader,
}

impl Due {
    /// A claimed ticket with an old record, quiet for an hour. Twenty finished tickets and one
    /// with a damaged record have waited longer.
    async fn new() -> Self {
        let f = Fixture::new().await;
        f.store.prepare_event_window().await.unwrap();
        let (key, machine) = f.machine(Permission::Write).await;
        let agent = f.agent(&key, &machine, &native_binding()).await;
        let mut seed = f.pool.begin().await.unwrap();
        sqlx::raw_sql(include_str!("due_health.sql"))
            .execute(&mut *seed)
            .await
            .unwrap();
        sqlx::query(
            "WITH settings AS (UPDATE checklist.projects SET details=details||$2::jsonb WHERE id=$1),
             holder AS (INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,
                principal,phase,state,authorization_generation)
                VALUES($1,'attempt',1,$3,$4,$4,'implementation','active',1))
             UPDATE checklist.tickets SET active_attempt_id='attempt',
                details=details||jsonb_build_object('work_health',$5::jsonb)
             WHERE project_id=$1 AND id=$3",
        )
        .bind(PROJECT)
        .bind(SETTINGS)
        .bind(TICKET)
        .bind(&agent.issuer_id)
        .bind(old_record())
        .execute(&mut *seed)
        .await
        .unwrap();
        seed.commit().await.unwrap();
        let subject = f.service.authenticate(&agent.access_token, Audience::Agent);
        let reader = Reader(subject.await.unwrap());
        Self { f, reader }
    }

    async fn check(&self, notes: HealthNotes) -> Vec<HealthFailure> {
        self.f.store.observe_due_health(notes).await.unwrap()
    }

    /// The revision, the minutes until the next check, the saved state and the number of notes.
    async fn ticket(&self, id: &str) -> (i64, Option<i64>, Value, i64) {
        sqlx::query_as(
            "SELECT t.revision::bigint,
                ceil(extract(epoch FROM t.health_due_at-clock_timestamp())/60)::bigint,
                COALESCE(t.details->'work_health','null'::jsonb),
                (SELECT count(*) FROM checklist.messages m WHERE (m.project_id,m.task_id)=(t.project_id,t.id))
             FROM checklist.tickets t WHERE t.project_id=$1 AND t.id=$2",
        )
        .bind(PROJECT)
        .bind(id)
        .fetch_one(&self.f.pool)
        .await
        .unwrap()
    }

    async fn view(&self) -> Value {
        let view = health_get(&self.f.store, &self.reader, &Health, PROJECT, TICKET).await;
        view.unwrap().data
    }

    async fn events(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.events WHERE entity_id=$1")
            .bind(TICKET)
            .fetch_one(&self.f.pool)
            .await
            .unwrap()
    }

    async fn make_due(&self) {
        sqlx::query(
            "UPDATE checklist.tickets SET health_due_at=clock_timestamp()-interval '1 second'
             WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(TICKET)
        .execute(&self.f.pool)
        .await
        .unwrap();
    }
}

pub(crate) async fn the_due_check_keeps_its_state_without_notes() {
    let due = Due::new().await;
    let unobserved = due.view().await;
    assert_eq!(unobserved["state"], "pending_check");
    assert_eq!(unobserved["note_withheld"], false);
    passes_every_ticket(&due).await;
    records_the_note_that_is_due(&due).await;
    shows_the_note_that_is_due(&due).await;
    sends_the_note_when_notes_are_on(&due).await;
}

/// One turn takes sixteen tickets. The damaged record is the first of them.
async fn passes_every_ticket(due: &Due) {
    let damaged = HealthFailure {
        ticket: "ID-100".into(),
        code: "CONFLICT",
    };
    assert_eq!(due.check(HealthNotes::Withheld).await, [damaged]);
    assert_eq!(due.check(HealthNotes::Withheld).await, []);
    assert_eq!(due.ticket("due-0").await.1, Some(5));
    for finished in 1..=20 {
        let (revision, next, state, notes) = due.ticket(&format!("due-{finished}")).await;
        assert_eq!((revision, next, notes, state), (1, None, 0, Value::Null));
    }
}

async fn records_the_note_that_is_due(due: &Due) {
    let (revision, next, state, notes) = due.ticket(TICKET).await;
    assert_eq!((revision, next, notes), (1, Some(15), 0));
    assert_eq!(state["withheld"], true);
    assert_eq!(state["target"]["id"], "attempt");
    assert!(state.get("baseline_at").is_none() && state["open"].is_null());
    assert_eq!(due.events().await, 0);
    // The next check changes nothing but its own time.
    due.make_due().await;
    assert_eq!(due.check(HealthNotes::Withheld).await, []);
    assert_eq!(due.ticket(TICKET).await, (1, Some(15), state, 0));
}

async fn shows_the_note_that_is_due(due: &Due) {
    let view = due.view().await;
    assert_eq!(view["state"], "current");
    assert_eq!(view["note_withheld"], true);
    assert!(view["request_id"].is_null() && view["next_check_at"].is_null());
}

/// On the day that the notes go out, the same check sends the request.
async fn sends_the_note_when_notes_are_on(due: &Due) {
    due.make_due().await;
    assert_eq!(due.check(HealthNotes::Sent).await, []);
    let (revision, next, state, notes) = due.ticket(TICKET).await;
    assert_eq!((revision, next, notes), (2, Some(2), 1));
    assert_eq!(state["withheld"], false);
    let view = due.view().await;
    assert_eq!(view["state"], "awaiting_response");
    assert_eq!(view["request_id"], state["open"]["id"]);
}
