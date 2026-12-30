use crate::{identity_fixture::PROJECT, round_fixture::RoundFixture};
use checklist_store_media_authoring::Method as A;
use serde_json::{Value, json};
use uuid::Uuid;

use checklist_store_admission::TransactionWork;
use checklist_store_media_decisions::{Fault, TerminalMediaNotes, ticket_terminated};
use sqlx::PgConnection;
use std::sync::Mutex;

#[derive(Default)]
struct Notes {
    current: Mutex<Option<Value>>,
    sent: Mutex<Vec<(String, String, Option<Value>)>>,
}

impl TerminalMediaNotes for Notes {
    async fn current(
        &self,
        _db: &mut PgConnection,
        _project: &str,
        task: &str,
    ) -> Result<Option<Value>, Fault> {
        Ok((task == "terminal-first")
            .then(|| self.current.lock().unwrap().clone())
            .flatten())
    }

    async fn append(
        &self,
        _db: &mut PgConnection,
        _project: &str,
        task: &str,
        body: &str,
        fence: Option<&Value>,
    ) -> Result<TransactionWork<String>, Fault> {
        let route = fence
            .filter(|fence| {
                fence["generation"] == 1 && fence["grant"]["project_grant_generation"] == 2
            })
            .cloned();
        self.sent
            .lock()
            .unwrap()
            .push((task.into(), body.into(), route));
        Ok(TransactionWork::new(Uuid::new_v4().to_string()))
    }
}

#[checklist_test_pg::pg_test]
async fn terminal_media_waits_for_last_done_and_reuses_only_the_saved_route() {
    let h = RoundFixture::new().await;
    h.seed_type().await;
    let pool = &h.fixture.pool;
    seed_terminal_tickets(pool).await;
    let (empty, review) = link_review_rounds(&h).await;

    let notes = Notes::default();
    let saved = json!({
        "project":PROJECT,"task":"terminal-first","session":"former-orchestrator","generation":1,
        "grant":{"project_grant_generation":2,"designation":null},"triage":"former-triage"
    });
    *notes.current.lock().unwrap() = Some(saved.clone());
    let worker = finish_first_ticket(&h, &notes, &empty).await;
    seed_legacy_route(pool, &review, &saved).await;
    assert_last_done_warnings(&h, &notes, worker, &saved).await;
    assert_canceled_warning_drops_stale_route(&h, &notes, worker).await;
}

async fn seed_terminal_tickets(pool: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
                 VALUES($1,'terminal-epic','ID-TERMINAL',1,'Terminal media fixtures')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    for (id, label, category, order) in [
        ("terminal-queued", "Queued", "queued", 1_i64),
        ("terminal-done", "Done", "done", 2),
        ("terminal-canceled", "Canceled", "canceled", 3),
    ] {
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
                     VALUES($1,$2,1,$3,$4,$5)",
        )
        .bind(PROJECT)
        .bind(id)
        .bind(label)
        .bind(category)
        .bind(order)
        .execute(pool)
        .await
        .unwrap();
    }
    for (id, key) in [("terminal-first", "ID-901"), ("terminal-second", "ID-902")] {
        sqlx::query(
            "INSERT INTO checklist.tickets(project_id,id,key,revision,title,epic_id,status_id,readiness)
                     VALUES($1,$2,$3,1,'Synthetic terminal ticket','terminal-epic','terminal-queued','draft')",
        )
        .bind(PROJECT)
        .bind(id)
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    }
}

async fn link_review_rounds(h: &RoundFixture) -> (Value, Value) {
    let empty = h.author(A::RoundCreate,
        &json!({"type_id":"fixture-text","title":"Empty linked Draft","task_id":"terminal-first"})).await;
    let review = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Terminal review","task_id":"terminal-first"}),
        )
        .await;
    let item = h
        .author(
            A::ItemCreate,
            &json!({"round_id":review["id"],"title":"Pending item"}),
        )
        .await;
    h.author(
        A::ItemLinkTask,
        &json!({"round_id":review["id"],"item_id":item["id"],"expected_revision":item["revision"],
            "task_id":"terminal-second"}),
    )
    .await;

    (empty, review)
}

async fn transition(
    pool: &sqlx::PgPool,
    notes: &Notes,
    task: &str,
    status: &str,
) -> Vec<checklist_store_events::EventDraft> {
    let mut db = pool.begin().await.unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET status_id=$3,revision=revision+1
        WHERE project_id=$1 AND id=$2 AND status_id IS DISTINCT FROM $3",
    )
    .bind(PROJECT)
    .bind(task)
    .bind(status)
    .execute(&mut *db)
    .await
    .unwrap();
    let events = ticket_terminated(&mut db, PROJECT, task, notes)
        .await
        .unwrap();
    db.commit().await.unwrap();
    events
}

async fn finish_first_ticket(h: &RoundFixture, notes: &Notes, empty: &Value) -> Uuid {
    let pool = &h.fixture.pool;
    let first = transition(pool, notes, "terminal-first", "terminal-done").await;
    assert!(first.is_empty());
    assert!(notes.sent.lock().unwrap().is_empty());
    let worker = Uuid::new_v4();
    for _ in 0..8 {
        h.fixture
            .store
            .terminal_media_turn_with(worker, notes)
            .await
            .unwrap();
    }
    assert_eq!(h.header(&empty["id"], false).await["state"], "archived");
    *notes.current.lock().unwrap() = None;
    worker
}

async fn seed_legacy_route(pool: &sqlx::PgPool, review: &Value, saved: &Value) {
    // Model an older round with no saved map. Only the original system note
    // and its orchestrator delivery can establish the retained route.
    sqlx::query(
        "UPDATE checklist.internal_receipts SET details=details::jsonb - 'fence'
        WHERE project_id=$1 AND subject_id='terminal-first' AND family='media_terminal_trigger'",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,
            origin,kind,effective_audience,body,created_at)
         VALUES($1,'legacy-first-warning',1,'terminal-first','system','system',
            'system','note','orchestrator','Earlier warning',clock_timestamp())",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    for (id, session, role) in [
        (
            "legacy-orchestrator",
            "former-orchestrator",
            "triage_orchestrator",
        ),
        ("legacy-holder", "other-holder", "holder"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
                recipient_generation,recipient_role,state,created_at,external_outcome,details)
             VALUES($1,$2,1,'legacy-first-warning',$3,1,$4,'queued',clock_timestamp(),
                'never_dispatched',$5)",
        )
        .bind(PROJECT)
        .bind(id)
        .bind(session)
        .bind(role)
        .bind(json!({"triage_id":"former-triage","recipient_grant":saved["grant"]}))
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "UPDATE checklist.media_records SET details=
            (details - 'done_task_orchestrators') ||
            jsonb_build_object('done_task_warning',jsonb_build_object(
                'task_id','terminal-first','message_id','legacy-first-warning'))
         WHERE project_id=$1 AND id=$2 AND payload_id IS NULL",
    )
    .bind(PROJECT)
    .bind(review["id"].as_str().unwrap())
    .execute(pool)
    .await
    .unwrap();
}

async fn assert_last_done_warnings(h: &RoundFixture, notes: &Notes, worker: Uuid, saved: &Value) {
    let pool = &h.fixture.pool;
    assert!(
        transition(pool, notes, "terminal-second", "terminal-done")
            .await
            .is_empty()
    );
    assert!(
        notes.sent.lock().unwrap().is_empty(),
        "the ticket writer must not dispatch notes"
    );
    for _ in 0..9 {
        h.fixture
            .store
            .terminal_media_turn_with(worker, notes)
            .await
            .unwrap();
    }
    let warnings = notes.sent.lock().unwrap().clone();
    assert_eq!(warnings.len(), 2);
    assert_eq!(
        warnings[0],
        (
            "terminal-first".into(),
            "Terminal review has 1 undecided items; it stays open".into(),
            Some(saved.clone())
        )
    );
    assert_eq!(warnings[1].0, "terminal-second");
    assert!(warnings[1].2.is_none());
    assert!(
        transition(pool, notes, "terminal-second", "terminal-done")
            .await
            .is_empty()
    );
    h.fixture
        .store
        .terminal_media_turn_with(Uuid::new_v4(), notes)
        .await
        .unwrap();
    assert_eq!(notes.sent.lock().unwrap().len(), 2);
}

async fn assert_canceled_warning_drops_stale_route(h: &RoundFixture, notes: &Notes, worker: Uuid) {
    let pool = &h.fixture.pool;
    // The old route must retain its original fence and fall back to pickup
    // when the delivery no longer matches the current receiving authority.
    sqlx::query(
        "UPDATE checklist.deliveries SET recipient_generation=3
         WHERE project_id=$1 AND id='legacy-orchestrator'",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();

    assert!(
        transition(pool, notes, "terminal-second", "terminal-canceled")
            .await
            .is_empty()
    );
    assert!(
        transition(pool, notes, "terminal-second", "terminal-canceled")
            .await
            .is_empty()
    );
    assert_eq!(notes.sent.lock().unwrap().len(), 2);
    for _ in 0..6 {
        h.fixture
            .store
            .terminal_media_turn_with(worker, notes)
            .await
            .unwrap();
    }
    let warnings = notes.sent.lock().unwrap().clone();
    assert_eq!(warnings.len(), 4);
    assert!(warnings[2].1.contains("ID-902 is canceled"));
    assert!(warnings[2].2.is_none());
}

struct NoInline;
impl TerminalMediaNotes for NoInline {
    async fn current(
        &self,
        _: &mut sqlx::PgConnection,
        _: &str,
        _: &str,
    ) -> Result<Option<Value>, checklist_store_media_decisions::Fault> {
        Ok(None)
    }
    async fn append(
        &self,
        _: &mut sqlx::PgConnection,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&Value>,
    ) -> Result<
        checklist_store_admission::TransactionWork<String>,
        checklist_store_media_decisions::Fault,
    > {
        panic!("the ticket writer must only freeze durable warning work")
    }
}

#[checklist_test_pg::pg_test]
async fn terminal_media_warning_restarts_after_one_bounded_page() {
    use checklist_store_admission::proof::AdmissionKey;
    use checklist_store_runtime::Store;
    let h = RoundFixture::new().await;
    h.seed_type().await;
    let pool = &h.fixture.pool;
    seed_warning_page(&h).await;
    let transition = async || {
        let mut db = pool.begin().await.unwrap();
        sqlx::query(
            "UPDATE checklist.tickets SET status_id='terminal-page-canceled'
            WHERE project_id=$1 AND id='terminal-page-1'",
        )
        .bind(PROJECT)
        .execute(&mut *db)
        .await
        .unwrap();
        ticket_terminated(&mut db, PROJECT, "terminal-page-1", &NoInline)
            .await
            .unwrap();
        db.commit().await.unwrap();
    };
    transition().await;
    let count = async || {
        sqlx::query_as::<_, (i64, i64)>("SELECT count(*),count(DISTINCT task_id)
            FROM checklist.messages WHERE project_id=$1 AND origin='system' AND task_id LIKE 'terminal-page-%'")
            .bind(PROJECT).fetch_one(pool).await.unwrap()
    };
    assert_eq!(count().await, (0, 0));
    for _ in 0..3 {
        h.fixture
            .store
            .terminal_media_turn(Uuid::new_v4())
            .await
            .unwrap();
    }
    let (first, distinct) = count().await;
    assert_eq!(first, distinct);
    assert_eq!(first, 8);
    let restarted = Store::for_verified_primary(
        pool.clone(),
        h.fixture.store.identity(),
        AdmissionKey::new(&[53; 32]),
    );
    for _ in 0..4 {
        restarted.terminal_media_turn(Uuid::new_v4()).await.unwrap();
    }
    assert_eq!(count().await, (19, 19));
    transition().await;
    restarted.terminal_media_turn(Uuid::new_v4()).await.unwrap();
    assert_eq!(count().await, (19, 19));
}

async fn seed_warning_page(h: &RoundFixture) {
    let pool = &h.fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'terminal-page-epic','ID-PAGES',1,'Synthetic warning pages')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'terminal-page-queued',1,'Queued page','queued',1),
              ($1,'terminal-page-canceled',1,'Canceled page','canceled',2)",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,title,epic_id,status_id,readiness)
        SELECT $1,'terminal-page-'||n,'ID-PAGE-'||n,1,'Synthetic ticket',
               'terminal-page-epic','terminal-page-queued','draft' FROM generate_series(1,19) n")
        .bind(PROJECT).execute(pool).await.unwrap();
    let round = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text",
        "title":"Synthetic warning pages","task_id":"terminal-page-1"}),
        )
        .await;
    sqlx::query("INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,task_id,state,details)
        SELECT 'terminal-page-item-'||n,$1,1,'media_item',$2,'terminal-page-'||n,'draft','{}'
        FROM generate_series(2,19) n")
        .bind(PROJECT).bind(round["id"].as_str().unwrap()).execute(pool).await.unwrap();
}
