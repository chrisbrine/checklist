use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding, pair, sign_command,
};
use axum::{
    body::{BodyDataStream, to_bytes},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::Response,
};
use checklist_api::{activity::{health_response, history_response}, base::limits::{MIB, PART_BYTES, TRANSIENT_BYTES}};
use checklist_api_registry::Events;
use checklist_domain::identity::{Audience, EnrollmentPurpose, KeyPurpose, Permission};
use checklist_store_activity::{CursorKey, EventPage, HistoryQuery, HistorySubject, Start};
use checklist_store_activity_service::activity::{
    ActivityRequest, HealthAnswer, HealthFacts, HealthLookup, HealthTarget, Progress,
};
use checklist_store_activity_service::events::{EventMonth, RetirementApproval};
use checklist_store_admission::{ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_core::{Error, Identity, InitialMode};
use checklist_store_identity::Credentials;
use checklist_store_projects::ReadError;
use checklist_store_runtime::activity::{AuthorizeActivity, Coverage, health_get, health_respond};
use checklist_store_runtime::identity::IdentityService;
use checklist_store_runtime::{Store, communication};
use futures_util::StreamExt;
use serde_json::{Value, json, value::RawValue};
use sqlx::{PgConnection, PgPool};
use std::{sync::Arc, time::Duration as WallDuration};
use time::{Duration, Month, OffsetDateTime, macros::datetime};
use tokio::{
    sync::{Semaphore, watch},
    time::timeout,
};
use uuid::Uuid;

const KEY: [u8; 32] = [18; 32];
const TICKET: &str = "activity-ticket";
const OTHER: &str = "activity-other";
const JAN: OffsetDateTime = datetime!(2024-01-31 23:59:59 UTC);
const FEB: OffsetDateTime = datetime!(2024-02-01 00:00:00 UTC);

struct Case {
    db: Fixture,
    key: CursorKey,
}

impl Case {
    async fn new() -> Self {
        let db = Fixture::new().await;
        db.store.prepare_event_window().await.unwrap();
        seed(&db.pool).await;
        Self {
            db,
            key: CursorKey::new(1, KEY),
        }
    }

    fn owner(&self) -> Authority {
        Authority::new(&self.db, &self.db.owner)
    }

    async fn agent(&self) -> Credentials {
        let (key, machine, native) = self.agent_machine().await;
        self.db.agent(&key, &machine, &native).await
    }

    async fn agent_machine(&self) -> (Key, Credentials, checklist_domain::identity::BrokerBinding) {
        let key = Key::new();
        let mut approval = machine_approval(Permission::Write);
        approval.workspaces[0].capabilities = [
            "events",
            "history_list",
            "work_health_get",
            "work_health_respond",
            "session_inbox",
            "message_send",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let target = key.target("activity-machine", KeyPurpose::MachineAttestation);
        let purpose = EnrollmentPurpose::MachineEnroll;
        let signed = sign_command(
            &self.db,
            "POST /v1/auth/machines/enrollments",
            None,
            &json!({"purpose":purpose,"target":target,"machine":approval}),
        )
        .await;
        let approved = self
            .db
            .service
            .approve_enrollment(
                &self.db.owner.access_token,
                signed.mutation(),
                target,
                Some(approval.clone()),
                purpose,
            )
            .await
            .unwrap()
            .1
            .unwrap();
        let machine = pair(&self.db.service, Audience::Machine, &approved, &key).await;
        let mut native = native_binding();
        native
            .capabilities
            .clone_from(&approval.workspaces[0].capabilities);
        (key, machine, native)
    }

    async fn designation(&self, args: Value) {
        let method = "checklist_orchestrator_set";
        let signed = sign_command(&self.db, method, None, &args).await;
        let result = self
            .db
            .service
            .submit_owner(
                &self.db.owner.access_token,
                signed.command(method, None, &args),
                |db, proof| Box::pin(apply_owner_designation(db, args.clone(), proof)),
            )
            .await
            .unwrap();
        assert!(matches!(
            result.outcome,
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(_)))
        ));
    }

    async fn event_page(&self, auth: &Authority, start: Start<'_>) -> EventPage {
        self.db
            .store
            .activity_events(auth, &self.key, start)
            .await
            .unwrap()
    }

    async fn history(
        &self,
        auth: &Authority,
        task: &str,
        cursor: Option<&str>,
        limit: Option<i64>,
    ) -> Result<History, ReadError> {
        self.history_page(
            auth,
            HistoryQuery {
                project: PROJECT,
                subject: HistorySubject::Task(task),
                after: cursor,
                limit,
            },
        )
        .await
    }

    async fn history_page(
        &self,
        auth: &Authority,
        query: HistoryQuery<'_>,
    ) -> Result<History, ReadError> {
        let budget = Arc::new(Semaphore::new(TRANSIENT_BYTES));
        let response = self.history_response(auth, query, &budget).await?;
        assert_eq!(response.headers()["cache-control"], "no-store");
        let bytes = to_bytes(response.into_body(), TRANSIENT_BYTES)
            .await
            .unwrap();
        Ok(History::decode(&bytes))
    }

    async fn history_response(
        &self,
        auth: &Authority,
        query: HistoryQuery<'_>,
        budget: &Arc<Semaphore>,
    ) -> Result<Response, ReadError> {
        history_response(&self.db.store, auth, &self.key, query, |bytes| {
            budget.clone().try_acquire_many_owned(bytes as u32).ok()
        })
        .await
    }

    async fn send_owner_note(&self, args: Value) -> String {
        let method = "message_send";
        let signed = sign_command(&self.db, method, Some(PROJECT), &args).await;
        let result = self
            .db
            .service
            .submit_owner(
                &self.db.owner.access_token,
                signed.command(method, Some(PROJECT), &args),
                |db, proof| Box::pin(apply_owner_note(db, method, args.clone(), proof)),
            )
            .await
            .unwrap();
        match result.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(record))) => {
                record["id"].as_str().unwrap().into()
            }
            other => panic!("unexpected owner note receipt: {other:?}"),
        }
    }
}

struct History {
    events: Vec<Value>,
    messages: Vec<Box<RawValue>>,
    has_more: bool,
    next_cursor: String,
}

impl History {
    fn decode(body: &[u8]) -> Self {
        let fields: std::collections::BTreeMap<String, Box<RawValue>> =
            serde_json::from_slice(body).unwrap();
        Self {
            events: serde_json::from_str(fields["events"].get()).unwrap(),
            messages: serde_json::from_str(fields["messages"].get()).unwrap(),
            has_more: serde_json::from_str(fields["has_more"].get()).unwrap(),
            next_cursor: serde_json::from_str(fields["next_cursor"].get()).unwrap(),
        }
    }
}

#[derive(Clone)]
struct Authority {
    identity: Arc<IdentityService>,
    audience: Audience,
    access: String,
}

impl Authority {
    fn new(db: &Fixture, auth: &Credentials) -> Self {
        Self {
            identity: db.service.clone(),
            audience: auth.audience,
            access: auth.access_token.clone(),
        }
    }
}

impl AuthorizeActivity for Authority {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        request: ActivityRequest<'_>,
    ) -> Result<Coverage, Error> {
        // The component test uses actual enrolled credentials and locks each
        // current scoped grant/designation. 3I will pass the same-transaction
        // identity verifier through this port.
        let subject = self
            .identity
            .authenticate(&self.access, self.audience)
            .await
            .map_err(Error::from)?;
        let mut projects: Vec<(String, i64)> = sqlx::query_as(
            "SELECT project_id::text,generation::bigint FROM checklist.project_grants
             WHERE issuer_id=$1 AND revoked_at IS NULL AND ($2::text IS NULL OR project_id=$2)
               AND ($3 OR capabilities ? $4::text) ORDER BY project_id FOR SHARE",
        )
        .bind(subject.issuer_id())
        .bind(request.project)
        .bind(self.audience == Audience::Owner)
        .bind(request.method)
        .fetch_all(&mut *db)
        .await?;
        let designation = if self.audience == Audience::Agent {
            communication::current_designation(db, &subject)
                .await
                .unwrap()
        } else {
            None
        };
        let designation = if let Some(designation) = designation {
            let generation: i64 = sqlx::query_scalar(
                "SELECT generation::bigint FROM checklist.project_grants
                 WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL FOR SHARE",
            )
            .bind(&designation.home_project)
            .bind(subject.issuer_id())
            .fetch_one(&mut *db)
            .await?;
            let designated: Vec<String> = sqlx::query_scalar(
                "SELECT id::text FROM checklist.projects WHERE NOT archived
                 AND ($1::text IS NULL OR id=$1) ORDER BY id",
            )
            .bind(request.project)
            .fetch_all(db)
            .await?;
            add_designated_projects(&mut projects, designated, generation);
            Some((designation.id, designation.generation, generation))
        } else {
            None
        };
        Coverage::new(subject, projects, designation)
    }
}

fn add_designated_projects(
    projects: &mut Vec<(String, i64)>,
    designated: Vec<String>,
    generation: i64,
) {
    for id in designated {
        if !projects.iter().any(|(project, _)| project == &id) {
            projects.push((id, generation));
        }
    }
}

async fn seed(pool: &PgPool) {
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1),($2)")
        .bind(PROJECT)
        .bind(OTHER_PROJECT)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Synthetic')")
        .bind(PROJECT).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'active',1,'Active','active',1),($1,'queued',1,'Queued','queued',2)",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
        VALUES($1,$2,'ID-1',1,'epic','active','Activity','ready'),($1,$3,'ID-2',1,'epic','queued','Other','ready')")
        .bind(PROJECT).bind(TICKET).bind(OTHER).execute(pool).await.unwrap();
    sqlx::raw_sql(
        "CREATE TABLE checklist.events_2024_01 PARTITION OF checklist.events
                      FOR VALUES FROM ('2024-01-01 00:00:00+00') TO ('2024-02-01 00:00:00+00');
                  CREATE TABLE checklist.events_2024_02 PARTITION OF checklist.events
                      FOR VALUES FROM ('2024-02-01 00:00:00+00') TO ('2024-03-01 00:00:00+00')",
    )
    .execute(pool)
    .await
    .unwrap();
}

struct Draft<'a> {
    kind: &'a str,
    project: &'a str,
    entity: &'a str,
    at: OffsetDateTime,
    data: Value,
}

impl<'a> Draft<'a> {
    fn ticket(kind: &'a str, at: OffsetDateTime) -> Self {
        Self {
            kind,
            at,
            project: PROJECT,
            entity: TICKET,
            data: json!({"synthetic_payload":"private"}),
        }
    }
}

async fn append<'a>(pool: &PgPool, drafts: impl IntoIterator<Item = Draft<'a>>) {
    let drafts: Vec<_> = drafts.into_iter().collect();
    let mut tx = pool.begin().await.unwrap();
    let head: i64 = sqlx::query_scalar(
        "UPDATE checklist.installation SET event_head=event_head+$1 RETURNING event_head-$1",
    )
    .bind(drafts.len() as i64)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    for (i, draft) in drafts.into_iter().enumerate() {
        let seq = head + i as i64 + 1;
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO checklist.event_ids(id,seq,occurred_at) VALUES($1,$2,$3)")
            .bind(&id)
            .bind(seq)
            .bind(draft.at)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.events(seq,id,occurred_at,project_id,entity_id,actor,kind,entity_kind,
                entity_revision,visibility,payload)
             VALUES($1,$2,$3,$4,$5,'fixture-actor',$6,'task',1,'project',$7)")
            .bind(seq).bind(id).bind(draft.at).bind(draft.project).bind(draft.entity)
            .bind(draft.kind).bind(draft.data).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
}

fn changes(wire: &str) -> Vec<Value> {
    wire.split("\n\n")
        .filter(|frame| frame.starts_with("event: change\n"))
        .map(|frame| {
            serde_json::from_str(
                frame
                    .lines()
                    .find_map(|line| line.strip_prefix("data: "))
                    .unwrap(),
            )
            .unwrap()
        })
        .collect()
}

fn frame_ids(wire: &str) -> Vec<&str> {
    wire.lines()
        .filter_map(|line| line.strip_prefix("id: "))
        .collect()
}

fn kinds(page: &History) -> Vec<&str> {
    page.events
        .iter()
        .map(|value| value["kind"].as_str().unwrap())
        .collect()
}

fn code<T>(result: Result<T, Error>) -> &'static str {
    result.err().expect("expected a refusal").code()
}

fn read_code<T>(result: Result<T, ReadError>) -> &'static str {
    match result.err().expect("expected a refusal") {
        ReadError::Auth(error) => error.code(),
        ReadError::Rule(code, _) => code,
    }
}

struct Facts {
    target: Option<HealthTarget>,
    progress: Option<Progress>,
}

impl HealthLookup for Facts {
    async fn facts(
        &self,
        _db: &mut PgConnection,
        _project: &str,
        _task: &str,
    ) -> Result<HealthFacts, Error> {
        Ok(HealthFacts {
            active_attention: true,
            target: self.target.clone(),
            progress: self.progress.clone(),
            session_state: Some("active".into()),
            last_seen: None,
            known_waits: Vec::new(),
            running_jobs: Vec::new(),
        })
    }
}

async fn configure(case: &Case, agent: &Credentials, base: OffsetDateTime) -> Facts {
    sqlx::query("UPDATE checklist.projects SET details=details||$2 WHERE id=$1").bind(PROJECT)
        .bind(json!({"work_health_settings":{"enabled":true,"inactivity_minutes":15,"response_grace_minutes":2}}))
        .execute(&case.db.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation)
        VALUES($1,'activity-attempt',1,$2,$3,$3,'implementation','active',1)")
        .bind(PROJECT).bind(TICKET).bind(&agent.issuer_id).execute(&case.db.pool).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET active_attempt_id='activity-attempt',created_at=$3 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(TICKET).bind(base).execute(&case.db.pool).await.unwrap();
    Facts {
        target: Some(HealthTarget {
            kind: "attempt".into(),
            id: "activity-attempt".into(),
            phase: "implementation".into(),
            session_id: agent.issuer_id.clone(),
            generation: 1,
        }),
        progress: Some(Progress {
            at: base.unix_timestamp(),
            clock: "ticket_attempt".into(),
            token: "checkpoint-1".into(),
        }),
    }
}

pub(crate) async fn health() -> Value {
    let case = Case::new().await;
    let auth = case.owner();
    let agent = case.agent().await;
    let start = OffsetDateTime::now_utc() - Duration::hours(1);
    let facts = &configure(&case, &agent, start).await;
    let observe = async |seconds| {
        case.db
            .store
            .observe_activity_health(facts, PROJECT, TICKET, start + Duration::seconds(seconds))
            .await
            .unwrap();
        health_get(&case.db.store, &auth, facts, PROJECT, TICKET)
            .await
            .unwrap()
            .data
    };
    let current = observe(899).await;
    let request = observe(900).await;
    let delivery = &request["deliveries"][0];
    assert_eq!(delivery["recipient_session_id"], agent.issuer_id);
    assert_eq!(delivery["state"], "queued");
    let before_grace = observe(1019).await;
    let silence = observe(1020).await;
    let repeated = observe(1600).await;
    let claim_status: (String,String) = sqlx::query_as(
        "SELECT active_attempt_id::text,status_id::text FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    ).bind(PROJECT).bind(TICKET).fetch_one(&case.db.pool).await.unwrap();
    assert_health_notices(&case, &auth).await;
    assert_eq!(repeated["revision"], silence["revision"]);
    json!({"current":current["state"],"request":request["state"],"before_grace":before_grace["state"],
        "silence":silence["state"],"stable_request":request["request_id"]==repeated["request_id"],
        "one_silence_note":!silence["no_response_note_id"].is_null() && silence["no_response_note_id"]==repeated["no_response_note_id"],
        "same_claim":claim_status.0=="activity-attempt","same_status":claim_status.1,"push_unavailable":delivery["push_state"]=="unavailable"})
}

async fn assert_health_notices(case: &Case, auth: &Authority) {
    let protected_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND task_id=$2
         AND details->>'protected_notice'='work_health' AND author_kind='system'",
    )
    .bind(PROJECT)
    .bind(TICKET)
    .fetch_one(&case.db.pool)
    .await
    .unwrap();
    assert_eq!(protected_count, 2);
    let history = case.history(auth, TICKET, None, None).await.unwrap();
    assert_eq!(history.messages.len(), 2);
    assert_eq!(
        history
            .messages
            .iter()
            .filter(|raw| raw.get().contains("No response"))
            .count(),
        1
    );
}

#[path = "history_pages.rs"]
mod history_pages;
pub(crate) use history_pages::{boundaries, designation, hole};

async fn apply_owner_designation(
    db: &mut sqlx::PgConnection, args: Value, proof: checklist_store_runtime::identity::VerifiedOwner,
) -> Result<checklist_store_admission::TransactionWork<checklist_store_admission::CommandOutcome>, Error> {
    communication::set_owner(db, &args, &proof).await
}

async fn apply_owner_note(
    db: &mut sqlx::PgConnection, method: &'static str, args: Value, proof: checklist_store_runtime::identity::VerifiedOwner,
) -> Result<checklist_store_admission::TransactionWork<checklist_store_admission::CommandOutcome>, Error> {
    communication::apply(db, method, PROJECT, &args, communication::Author::Owner(&proof)).await
}

#[path = "history_reads.rs"]
mod history_reads;
pub(crate) use history_reads::{
    exact_history_hydration, history_large_revisions, history_revisions, scope_and_cached_validator,
};

#[path = "work_health.rs"]
mod work_health;
pub(crate) use work_health::{health_closes_once, pickup_response_and_wait};

#[path = "event_replay.rs"]
mod event_replay;
pub(crate) use event_replay::{
    empty_replay_sends_ready_for_both_cursor_forms, listener_gap_uses_durable_catch_up,
    paged_replay_sends_ready_at_the_frontier, reset_before_the_frontier_closes_without_ready,
    scoped_backup_history,
};
