use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding, pair, sign_command,
};
use axum::{
    body::{BodyDataStream, to_bytes},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::Response,
};
use checklist_api::{
    activity::{Events, health_response, history_response},
    base::limits::{MIB, PART_BYTES, TRANSIENT_BYTES},
};
use checklist_domain::identity::{Audience, EnrollmentPurpose, KeyPurpose, Permission};
use checklist_store::{
    Error, Store,
    activity::{
        ActivityRequest, AuthorizeActivity, Coverage, CursorKey, HealthAnswer, HealthFacts,
        HealthLookup, HealthTarget, HistoryQuery, HistorySubject, Progress, Start, health_get,
        health_respond,
    },
    admission::{ReceiptBody, ReceiptOutcome, Terminal},
    base::{Identity, InitialMode},
    communication,
    events::{EventMonth, RetirementApproval},
    identity::{Credentials, IdentityService},
    projects::ReadError,
};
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
                |db, proof| {
                    let args = args.clone();
                    Box::pin(async move { communication::set_owner(db, &args, &proof).await })
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            result.outcome,
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(_)))
        ));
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
                |db, proof| {
                    let args = args.clone();
                    Box::pin(async move {
                        communication::apply(
                            db,
                            method,
                            PROJECT,
                            &args,
                            communication::Author::Owner(&proof),
                        )
                        .await
                    })
                },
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
            for id in designated {
                if !projects.iter().any(|(project, _)| project == &id) {
                    projects.push((id, generation));
                }
            }
            Some((designation.id, designation.generation, generation))
        } else {
            None
        };
        Coverage::new(subject, projects, designation)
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

pub async fn boundaries() -> Value {
    let case = Case::new().await;
    let authorizer = case.owner();
    let (watermark, bootstrap_value) = case
        .db
        .store
        .activity_bootstrap(&authorizer, &case.key, async |db, _| {
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.events")
                .fetch_one(db)
                .await?;
            Ok(count)
        })
        .await
        .unwrap();
    let before = case.history(&authorizer, TICKET, None, None).await.unwrap();
    assert_eq!(bootstrap_value, 0);
    let fillers = (0..198).map(|_| Draft {
        kind: "filler",
        entity: OTHER,
        ..Draft::ticket("filler", FEB)
    });
    append(
        &case.db.pool,
        [Draft::ticket("first", JAN), Draft::ticket("second", FEB)]
            .into_iter()
            .chain(fillers),
    )
    .await;
    let first = case
        .history(&authorizer, TICKET, Some(&before.next_cursor), Some(1))
        .await
        .unwrap();
    assert!(first.has_more);
    append(
        &case.db.pool,
        [Draft::ticket("backdated", JAN - Duration::days(20))],
    )
    .await;
    let rest = case
        .history(&authorizer, TICKET, Some(&first.next_cursor), None)
        .await
        .unwrap();
    let empty = case
        .history(&authorizer, TICKET, Some(&rest.next_cursor), None)
        .await
        .unwrap();
    let page = case
        .db
        .store
        .activity_events(&authorizer, &case.key, Start::Resume(&watermark))
        .await
        .unwrap();
    let page_changes = changes(&page.body);
    assert_eq!(page_changes.len(), 200);
    assert!(!page.caught_up);
    let halfway = frame_ids(&page.body)[0];
    let resumed = case
        .db
        .store
        .activity_events(&authorizer, &case.key, Start::Resume(halfway))
        .await
        .unwrap();
    let resumed = changes(&resumed.body);
    assert_eq!(resumed.len(), 200);
    assert_eq!(resumed.first().unwrap()["kind"], "second");
    assert_eq!(resumed.last().unwrap()["kind"], "backdated");
    assert_ne!(page_changes[0]["event_id"], resumed[0]["event_id"]);
    assert_eq!(page_changes[1]["event_id"], resumed[0]["event_id"]);
    let last = case
        .db
        .store
        .activity_events(&authorizer, &case.key, Start::Resume(&page.cursor))
        .await
        .unwrap();
    assert_eq!(changes(&last.body)[0]["kind"], "backdated");
    let idle = case
        .db
        .store
        .activity_events(&authorizer, &case.key, Start::Live(&last.cursor))
        .await
        .unwrap();
    append(&case.db.pool, [Draft::ticket("later", FEB)]).await;
    let later = case
        .db
        .store
        .activity_events(&authorizer, &case.key, Start::Live(&idle.cursor))
        .await
        .unwrap();
    assert_eq!(changes(&later.body)[0]["kind"], "later");
    assert!(!page.body.contains("synthetic_payload"));
    assert!(page_changes.iter().all(|event| event.get("seq").is_none()));
    json!({"first_page":kinds(&first), "resumed":kinds(&rest),
        "cursor_subject":read_code(case.history(&authorizer, OTHER, Some(&first.next_cursor), None).await),
        "caught_up":last.caught_up && idle.caught_up && idle.body.is_empty() && empty.events.is_empty(),
        "change_after_empty_page":changes(&later.body).len()==1,
        "opaque":page_changes.iter().all(|e| e.get("seq").is_none()) && rest.events.iter().all(|e| e.get("seq").is_none())})
}

pub async fn hole() -> Value {
    let case = Case::new().await;
    let auth = case.owner();
    let ready = case
        .db
        .store
        .activity_events(&auth, &case.key, Start::Now)
        .await
        .unwrap();
    append(
        &case.db.pool,
        [
            Draft::ticket("prefix", FEB),
            Draft::ticket("newer", FEB + Duration::seconds(1)),
            Draft::ticket("late", JAN),
        ],
    )
    .await;
    let stream = case
        .db
        .store
        .activity_events(&auth, &case.key, Start::Resume(&ready.cursor))
        .await
        .unwrap();
    let page = case.history(&auth, TICKET, None, None).await.unwrap();
    assert_eq!(
        changes(&stream.body)
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        kinds(&page)
    );
    let backup = Uuid::new_v4();
    sqlx::query("INSERT INTO checklist.backup_generations(id,revision,state,created_at,verified_at,applied_event_head)
        VALUES($1,1,'complete',now(),now(),3)").bind(backup.to_string()).execute(&case.db.pool).await.unwrap();
    case.db
        .store
        .retire_event_month(&RetirementApproval {
            identity: case.db.store.identity(),
            month: EventMonth::new(2024, Month::January).unwrap(),
            verified_backup: backup,
            covered_head: 3,
        })
        .await
        .unwrap();
    let (floor, epoch): (i64, i64) =
        sqlx::query_as("SELECT event_floor,event_window_epoch FROM checklist.installation")
            .fetch_one(&case.db.pool)
            .await
            .unwrap();
    assert_eq!((floor, epoch), (0, 1));
    assert_eq!(
        code(
            case.db
                .store
                .activity_events(&auth, &case.key, Start::Resume(&stream.cursor))
                .await
        ),
        "CURSOR_RESET"
    );
    assert_eq!(
        read_code(
            case.history(&auth, TICKET, Some(&page.next_cursor), None)
                .await
        ),
        "CURSOR_RESET"
    );
    let reserved: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.event_ids WHERE seq=3")
        .fetch_one(&case.db.pool)
        .await
        .unwrap();
    assert_eq!(reserved, 1);
    let after = case.history(&auth, TICKET, None, None).await.unwrap();
    json!({"before":kinds(&page),"after":kinds(&after)})
}

pub async fn designation() -> Value {
    let case = Case::new().await;
    let agent = case.agent().await;
    let auth = Authority::new(&case.db, &agent);
    let ready = case
        .db
        .store
        .activity_events(&auth, &case.key, Start::Now)
        .await
        .unwrap();
    append(
        &case.db.pool,
        (0..200).map(|_| Draft {
            project: OTHER_PROJECT,
            ..Draft::ticket("withheld", FEB)
        }),
    )
    .await;
    append(&case.db.pool, [Draft::ticket("visible", FEB)]).await;
    let hidden = case
        .db
        .store
        .activity_events(&auth, &case.key, Start::Resume(&ready.cursor))
        .await
        .unwrap();
    assert!(!hidden.caught_up);
    assert!(hidden.body.starts_with("event: checkpoint\n"));
    assert!(!hidden.body.contains(OTHER_PROJECT));
    let visible = case
        .db
        .store
        .activity_events(&auth, &case.key, Start::Resume(&hidden.cursor))
        .await
        .unwrap();
    assert_eq!(changes(&visible.body)[0]["kind"], "visible");
    case.designation(
        json!({"action":"designate","session_id":agent.issuer_id,"expected_revision":0}),
    )
    .await;
    let first = case.history(&auth, TICKET, None, Some(1)).await.unwrap();
    let retired = case
        .db
        .store
        .activity_events(&auth, &case.key, Start::Now)
        .await
        .unwrap();
    append(
        &case.db.pool,
        [Draft {
            project: OTHER_PROJECT,
            ..Draft::ticket("granted", FEB)
        }],
    )
    .await;
    let (wakes, receiver) = watch::channel(());
    let events = Events::new(case.db.store.clone(), case.key.clone(), receiver);
    let response = events
        .response(auth.clone(), &HeaderMap::new(), Some(&retired.cursor))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(response.headers()["x-accel-buffering"], "no");
    let mut body = response.into_body().into_data_stream();
    let first_frame = timeout(WallDuration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        changes(std::str::from_utf8(&first_frame).unwrap())[0]["kind"],
        "granted"
    );
    case.designation(json!({"action":"revoke","expected_revision":1}))
        .await;
    wakes.send_replace(());
    let reset = timeout(WallDuration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(reset.starts_with(b"event: reset\n"));
    assert!(
        timeout(WallDuration::from_secs(2), body.next())
            .await
            .unwrap()
            .is_none()
    );
    let fresh = case.history(&auth, TICKET, None, None).await.unwrap();
    json!({"old_stream":code(case.db.store.activity_events(&auth,&case.key,Start::Resume(&retired.cursor)).await),
        "old_history":read_code(case.history(&auth,TICKET,Some(&first.next_cursor),None).await),
        "home_readable":kinds(&fresh)==["visible"]})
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

pub async fn health() -> Value {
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
    let history = case.history(&auth, TICKET, None, None).await.unwrap();
    assert_eq!(history.messages.len(), 2);
    assert_eq!(
        history
            .messages
            .iter()
            .filter(|raw| raw.get().contains("No response"))
            .count(),
        1
    );
    assert_eq!(repeated["revision"], silence["revision"]);
    json!({"current":current["state"],"request":request["state"],"before_grace":before_grace["state"],
        "silence":silence["state"],"stable_request":request["request_id"]==repeated["request_id"],
        "one_silence_note":!silence["no_response_note_id"].is_null() && silence["no_response_note_id"]==repeated["no_response_note_id"],
        "same_claim":claim_status.0=="activity-attempt","same_status":claim_status.1,"push_unavailable":delivery["push_state"]=="unavailable"})
}

pub async fn scope_and_cached_validator() {
    let case = Case::new().await;
    let auth = case.owner();
    let facts = Facts {
        target: None,
        progress: None,
    };
    let old = health_get(&case.db.store, &auth, &facts, PROJECT, TICKET)
        .await
        .unwrap();
    let mut headers = HeaderMap::new();
    let tag = old.etag.clone();
    headers.insert("if-none-match", HeaderValue::from_str(&tag).unwrap());
    assert_eq!(
        health_response(old, &headers).status(),
        StatusCode::NOT_MODIFIED
    );
    // A different authorized representation can reuse the same decimal revision.
    let other = health_get(&case.db.store, &auth, &facts, PROJECT, OTHER)
        .await
        .unwrap();
    assert_eq!(health_response(other, &headers).status(), StatusCode::OK);
    let inactive = health_get(&case.db.store, &auth, &facts, PROJECT, OTHER)
        .await
        .unwrap();
    let mut old_tag = HeaderMap::new();
    old_tag.insert(
        "if-none-match",
        HeaderValue::from_str(&inactive.etag).unwrap(),
    );
    let ready = case
        .db
        .store
        .activity_events(&auth, &case.key, Start::Now)
        .await
        .unwrap();
    let old = case.db.store.identity();
    let advanced = Identity {
        incarnation: Uuid::new_v4(),
        ..old
    };
    sqlx::query("UPDATE checklist.installation SET incarnation=$1")
        .bind(advanced.incarnation)
        .execute(&case.db.pool)
        .await
        .unwrap();
    let store = Arc::new(Store::for_verified_primary(
        case.db.pool.clone(),
        advanced,
        checklist_store::admission::AdmissionKey::new(&[53; 32]),
    ));
    let (service, _) = crate::identity_fixture::service(&case.db.pool, advanced);
    let auth = Authority {
        identity: Arc::new(service),
        ..auth
    };
    // Token-family incarnation prevents the old issuer from reusing its validator.
    assert_eq!(
        read_code(health_get(&store, &auth, &facts, PROJECT, TICKET).await),
        "FORBIDDEN"
    );
    assert_eq!(
        code(
            store
                .activity_events(&auth, &case.key, Start::Resume(&ready.cursor))
                .await
        ),
        "FORBIDDEN"
    );
    let issuer = &case.db.owner.issuer_id;
    let mut envelope = auth
        .identity
        .reauth_challenge(issuer)
        .await
        .unwrap()
        .envelope;
    envelope.command_id = Uuid::new_v4();
    let fresh = auth
        .identity
        .finish_reauth(checklist_store::identity::ReauthenticateFinish {
            issuer_id: issuer.to_owned(),
            challenge_id: envelope.challenge_id,
            command_id: envelope.command_id,
            signature: case.db.owner_key.sign(&envelope),
        })
        .await
        .unwrap();
    let fresh_auth = Authority {
        access: fresh.access_token,
        ..auth
    };
    let current = health_get(&store, &fresh_auth, &facts, PROJECT, OTHER)
        .await
        .unwrap();
    assert_eq!(current.data, inactive.data);
    assert_eq!(health_response(current, &old_tag).status(), StatusCode::OK);
    assert_eq!(
        code(
            store
                .activity_events(&fresh_auth, &case.key, Start::Resume(&ready.cursor))
                .await
        ),
        "CURSOR_RESET"
    );
    assert!(matches!(
        Store::initialize(&case.db.pool, old, InitialMode::Writable).await,
        Err(Error::ContinuityUnproved)
    ));
}

pub async fn exact_history_hydration() {
    let case = Case::new().await;
    let auth = case.owner();
    sqlx::query("INSERT INTO checklist.messages
        (project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at)
        VALUES($1,'match',1,$2,'system','system','system','note','all','matching note',$4),
              ($1,'different',1,$3,'system','system','system','note','all','unrelated note',$4)")
        .bind(PROJECT).bind(TICKET).bind(OTHER).bind(FEB).execute(&case.db.pool).await.unwrap();
    append(
        &case.db.pool,
        [Draft {
            data: json!({"message_id":"match","reply_id":"different"}),
            ..Draft::ticket("message_saved", FEB)
        }],
    )
    .await;
    let history = case.history(&auth, TICKET, None, None).await.unwrap();
    assert_eq!(history.messages.len(), 1);
    assert!(history.messages[0].get().contains("matching note"));
    assert!(!history.messages[0].get().contains("unrelated note"));
}

pub async fn history_revisions(retract: bool) -> Value {
    const RICH: &str = r#"{"schema_version":1, "blocks":[{"type":"markdown","fallback":"Correction 1","block_id":"revision"}]}"#;
    let case = Case::new().await;
    let auth = case.owner();
    let digest = checklist_domain::identity::Digest::hash(
        br#"{"content":{"blocks":[{"block_id":"revision","fallback":"Correction 1","type":"markdown"}],"schema_version":1},"text":"Correction 1"}"#,
    );
    sqlx::query(
        "INSERT INTO checklist.messages
        (project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at)
        VALUES($1,'original',1,$2,'system','system','system','note','all','Original note',$4),
              ($1,'foreign-note',1,$3,'system','system','system','note','all','Unrelated note',$4)",
    )
    .bind(PROJECT).bind(TICKET).bind(OTHER).bind(FEB)
    .execute(&case.db.pool).await.unwrap();
    let original = Draft {
        data: json!({"message_id":"original","reply_id":"foreign-note"}),
        ..Draft::ticket("message_saved", FEB)
    };
    append(&case.db.pool, [original]).await;
    let total = if retract { 12 } else { 1 };
    for n in 1..=total {
        let message = format!("revision-{n}");
        let (kind, body) = if retract && n == 2 {
            ("retraction", "Withdrawn".into())
        } else {
            ("correction", format!("Correction {n}"))
        };
        let mut details = json!({"correction_of":"original"});
        if n == 1 {
            details["content_schema_version"] = json!(1);
            details["content_digest"] = json!(digest);
        }
        // Backdated timestamps prove that the cap and nested order use storage order.
        let timestamp = FEB + Duration::seconds(13 - n);
        sqlx::query(
            "INSERT INTO checklist.messages
             (project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at,details,content_source)
             VALUES($1,$2,1,$3,'system','system','system',$4,'all',$5,$6,$7,$8)",
        )
        .bind(PROJECT).bind(&message).bind(TICKET).bind(kind).bind(body).bind(timestamp)
        .bind(details).bind((n == 1).then_some(RICH)).execute(&case.db.pool).await.unwrap();
        append(
            &case.db.pool,
            [Draft {
                data: json!({"message_id":message}),
                ..Draft::ticket("message_saved", timestamp)
            }],
        )
        .await;
    }
    // Reject a stale or malformed cross-subject link as well as the event reference.
    sqlx::query(
        "UPDATE checklist.messages SET details=$2,kind='correction'
         WHERE project_id=$1 AND id='foreign-note'",
    )
    .bind(PROJECT)
    .bind(json!({"correction_of":"original"}))
    .execute(&case.db.pool)
    .await
    .unwrap();
    let page = case.history(&auth, TICKET, None, Some(1)).await.unwrap();
    assert_eq!(page.messages.len(), 1);
    let original: Value = serde_json::from_str(page.messages[0].get()).unwrap();
    assert_eq!(original["body"], "Original note");
    let revisions = original["note_revisions"]
        .as_array()
        .expect("linked revisions on the original page");
    assert!(
        revisions
            .iter()
            .all(|item| item["correction_of"] == original["id"])
    );

    let next = case
        .history(&auth, TICKET, Some(&page.next_cursor), Some(1))
        .await
        .unwrap();
    assert_eq!(next.messages.len(), 1);
    let correction: Value = serde_json::from_str(next.messages[0].get()).unwrap();
    assert_eq!(correction["correction_of"], original["id"]);
    assert_eq!(correction["note_revision_count"], 0);
    assert_eq!(correction["note_revisions"], json!([]));
    assert_eq!(correction["note_revisions_truncated"], false);
    assert_eq!(correction["content_digest"], json!(digest));
    assert!(next.messages[0].get().contains(RICH));
    if !retract {
        let raw: std::collections::BTreeMap<String, &RawValue> =
            serde_json::from_str(page.messages[0].get()).unwrap();
        assert!(raw["note_revisions"].get().contains(RICH));
        assert_eq!(revisions[0]["content_digest"], correction["content_digest"]);
        assert_eq!(
            revisions[0]["content_schema_version"],
            correction["content_schema_version"]
        );
    }
    json!({
        "state":original["note_revision_state"],"count":original["note_revision_count"],
        "truncated":original["note_revisions_truncated"],"has_more":page.has_more,
        "revision_text":revisions.iter().map(|item| &item["body"]).collect::<Vec<_>>(),
        "correction_state":correction["note_revision_state"],
        "content":correction["content"], "content_schema_version":correction["content_schema_version"],
        "content_digest":correction["content_digest"]
    })
}

pub async fn history_large_revisions() -> Value {
    let case = Case::new().await;
    let auth = case.owner();
    let original = case
        .send_owner_note(json!({"task_id":TICKET,"body":"Original note"}))
        .await;
    let reference = async |id: &str| {
        // 3I will emit the compatibility event scoped to this exact ticket.
        append(
            &case.db.pool,
            [Draft {
                data: json!({"message_id":id}),
                ..Draft::ticket("message_saved", FEB)
            }],
        )
        .await;
    };
    reference(&original).await;
    let bodies: Vec<_> = ('a'..='e')
        .map(|letter| letter.to_string().repeat(60_000))
        .collect();
    let mut corrections = Vec::new();
    for body in &bodies {
        let id = case
            .send_owner_note(
                json!({"task_id":TICKET,"kind":"correction","correction_of":original,"body":body}),
            )
            .await;
        reference(&id).await;
        corrections.push(id);
    }

    let query = || HistoryQuery {
        project: PROJECT,
        subject: HistorySubject::Task(TICKET),
        after: None,
        limit: Some(1),
    };
    let small = Arc::new(Semaphore::new(2 * MIB + PART_BYTES));
    assert_eq!(
        read_code(case.history_response(&auth, query(), &small).await),
        "PROJECTION_BUSY"
    );
    assert_eq!(small.available_permits(), 2 * MIB + PART_BYTES);

    let budget = Arc::new(Semaphore::new(TRANSIENT_BYTES));
    let response = case
        .history_response(&auth, query(), &budget)
        .await
        .unwrap();
    assert_eq!(response.headers()["content-type"], "application/json");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(budget.available_permits(), TRANSIENT_BYTES - 2 * PART_BYTES);
    let mut body = response.into_body().into_data_stream();
    let first = body.next().await.unwrap().unwrap();
    let second = body.next().await.unwrap().unwrap();
    assert_eq!(first.len(), PART_BYTES);
    assert!((1..=PART_BYTES).contains(&second.len()));
    assert!(body.next().await.is_none());
    assert_eq!(budget.available_permits(), TRANSIENT_BYTES - 2 * PART_BYTES);
    let mut wire = first.to_vec();
    wire.extend_from_slice(&second);
    drop((first, second));
    assert_eq!(budget.available_permits(), TRANSIENT_BYTES);

    let page = History::decode(&wire);
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0]["data"]["message_id"], original);
    assert_eq!(page.messages.len(), 1);
    let note: Value = serde_json::from_str(page.messages[0].get()).unwrap();
    assert_eq!(note["id"], original);
    assert_eq!(note["body"], "Original note");
    let revisions = note["note_revisions"].as_array().unwrap();
    assert_eq!(revisions.len(), bodies.len());
    for ((revision, body), id) in revisions.iter().zip(&bodies).zip(&corrections) {
        assert_eq!(revision["id"], *id);
        assert_eq!(revision["correction_of"], original);
        assert_eq!(revision["body"], *body);
    }
    let next = case
        .history(&auth, TICKET, Some(&page.next_cursor), Some(1))
        .await
        .unwrap();
    assert_eq!(next.events.len(), 1);
    assert_eq!(next.messages.len(), 1);
    let correction: Value = serde_json::from_str(next.messages[0].get()).unwrap();
    assert_eq!(correction["id"], corrections[0]);
    assert_eq!(correction["body"], bodies[0]);
    json!({
        "state":note["note_revision_state"], "count":note["note_revision_count"],
        "truncated":note["note_revisions_truncated"], "has_more":page.has_more,
        "revision_lengths":revisions.iter().map(|revision| revision["body"].as_str().unwrap().len()).collect::<Vec<_>>(),
        "next_is_first_correction":next.events[0]["data"]["message_id"] == correction["id"],
    })
}

pub async fn pickup_response_and_wait() {
    let case = Case::new().await;
    let agent = case.agent().await;
    let auth = Authority::new(&case.db, &agent);
    let start = OffsetDateTime::now_utc() - Duration::hours(1);
    let facts = configure(&case, &agent, start).await;
    case.db
        .store
        .observe_activity_health(&facts, PROJECT, TICKET, start + Duration::seconds(900))
        .await
        .unwrap();
    let pending = health_get(&case.db.store, &auth, &facts, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    let args = json!({"task_id":TICKET,"request_id":pending["request_id"],
        "expected_revision":pending["revision"],"known_wait":"Awaiting the fixture artifact"});
    let receipt = answer(&case, &agent, &facts, &args).await;
    assert_eq!(receipt["outcome"], "resumed");
    let resumed = health_get(&case.db.store, &auth, &facts, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    assert_eq!(resumed["state"], "current");
    assert_eq!(resumed["attention"], true);
    assert_eq!(resumed["last_progress_at"], pending["last_progress_at"]);
    assert_eq!(
        resumed["known_waits"][0]["reason"],
        "Awaiting the fixture artifact"
    );
    assert!(resumed["request_id"].is_null());
    let response_id = receipt["response_id"].as_str().unwrap();
    let reply: (String, String, String) = sqlx::query_as(
        "SELECT author_session_id::text,reply_to::text,kind FROM checklist.messages
         WHERE project_id=$1 AND task_id=$2 AND id=$3",
    )
    .bind(PROJECT)
    .bind(TICKET)
    .bind(response_id)
    .fetch_one(&case.db.pool)
    .await
    .unwrap();
    assert_eq!(
        reply,
        (
            agent.issuer_id.to_owned(),
            pending["request_id"].as_str().unwrap().into(),
            "reply".into()
        )
    );
    let future = OffsetDateTime::now_utc() + Duration::minutes(16);
    assert!(
        case.db
            .store
            .observe_activity_health(&facts, PROJECT, TICKET, future)
            .await
            .unwrap()
    );
    let overdue = health_get(&case.db.store, &auth, &facts, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    assert_eq!(overdue["reported_wait_overdue"], true);
    assert!(overdue["request_id"].is_null());
    assert!(
        !case
            .db
            .store
            .observe_activity_health(&facts, PROJECT, TICKET, future + Duration::seconds(1))
            .await
            .unwrap()
    );
    let jobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.worker_jobs WHERE project_id=$1")
            .bind(PROJECT)
            .fetch_one(&case.db.pool)
            .await
            .unwrap();
    assert_eq!(jobs, 0);
    let replay_args = json!({"request_id":pending["request_id"],"expected_revision":overdue["revision"],"progress":"Duplicate"});
    let replay = answer(&case, &agent, &facts, &replay_args).await;
    assert_eq!(
        replay,
        json!({"outcome":"resumed","request_id":pending["request_id"],"replayed":true})
    );
    let next = Facts {
        progress: Some(Progress {
            at: future.unix_timestamp(),
            clock: "ticket_attempt".into(),
            token: "checkpoint-2".into(),
        }),
        target: facts.target.clone(),
    };
    case.db
        .store
        .observe_activity_health(&next, PROJECT, TICKET, future)
        .await
        .unwrap();
    let progress = health_get(&case.db.store, &auth, &next, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    assert_eq!(progress["known_waits"], json!([]));
    assert_eq!(progress["attention"], false);

    // The other normal worker route saves the original reply only once.
    case.db
        .store
        .observe_activity_health(&next, PROJECT, TICKET, future + Duration::minutes(15))
        .await
        .unwrap();
    let pending = health_get(&case.db.store, &auth, &next, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    let note = json!({"task_id":TICKET,"reply_to":pending["request_id"],"body":"Continuing after the artifact"});
    let access = &agent.access_token;
    let subject = case
        .db
        .service
        .authenticate(access, Audience::Agent)
        .await
        .unwrap();
    let proof = case.db.service.mint(access, Audience::Agent).await.unwrap();
    let command = proof.command_id.to_string();
    let action = checklist_store::identity::AgentAction {
        method: "message_send",
        capability: "message_send",
        role: "worker",
        permission: Permission::Write,
    };
    let receipt = case
        .db
        .service
        .submit_agent(
            access,
            PROJECT,
            action,
            &command,
            Some(proof.proof()),
            &note,
            async |db| {
                let mut sent = communication::apply(
                    db,
                    "message_send",
                    PROJECT,
                    &note,
                    communication::Author::Worker(subject.issuer_id()),
                )
                .await?;
                let checklist_store::admission::CommandOutcome::Complete(Terminal::Success(
                    ReceiptBody::Inline(record),
                )) = &sent.outcome
                else {
                    return Err(Error::Conflict);
                };
                let id = record["id"].as_str().unwrap();
                let correlated = checklist_store::activity::reconcile_health_reply(
                    db, &next, &subject, PROJECT, TICKET, id,
                )
                .await
                .unwrap()
                .expect("correlated health reply");
                assert_eq!(correlated.outcome["outcome"], "resumed");
                assert_eq!(correlated.outcome["response_id"], id);
                sent.events.extend(correlated.events);
                Ok(sent)
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        receipt.outcome,
        ReceiptOutcome::Terminal(Terminal::Success(_))
    ));
    let exact_replies: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND task_id=$2 AND reply_to=$3",
    ).bind(PROJECT).bind(TICKET).bind(pending["request_id"].as_str().unwrap())
        .fetch_one(&case.db.pool).await.unwrap();
    assert_eq!(exact_replies, 1);
}

pub async fn health_closes_once() -> Value {
    let mut queued_orders = json!({});
    for (handoff, observe_first) in [(true, false), (false, false), (true, true), (false, true)] {
        let case = Case::new().await;
        let (key, machine, mut native) = case.agent_machine().await;
        let agent = case.db.agent(&key, &machine, &native).await;
        native.conversation = "next-conversation".into();
        let next = case.db.agent(&key, &machine, &native).await;
        let auth = case.owner();
        let start = OffsetDateTime::now_utc() - Duration::hours(1);
        let original = configure(&case, &agent, start).await;
        let observe = async |facts: &Facts, elapsed| {
            case.db
                .store
                .observe_activity_health(facts, PROJECT, TICKET, start + Duration::seconds(elapsed))
                .await
                .unwrap();
        };
        let get = async |facts: &Facts| {
            health_get(&case.db.store, &auth, facts, PROJECT, TICKET)
                .await
                .unwrap()
                .data
        };
        observe(&original, 900).await;
        let pending = get(&original).await;
        let request = pending["request_id"].as_str().unwrap();

        if handoff && !observe_first {
            let admitted = case
                .db
                .service
                .authenticate(&agent.access_token, Audience::Agent)
                .await
                .unwrap();
            let mut tx = case.db.pool.begin().await.unwrap();
            sqlx::query("UPDATE checklist.sessions SET authorization_generation=2 WHERE id=$1")
                .bind(&agent.issuer_id)
                .execute(&mut *tx)
                .await
                .unwrap();
            let response = HealthAnswer {
                expected_revision: pending["revision"].as_i64().unwrap(),
                request_id: request.into(),
                progress: Some("A superseded generation cannot close the check".into()),
                known_wait: None,
            };
            assert!(matches!(
                health_respond(&mut tx, &original, &admitted, PROJECT, TICKET, &response).await,
                Err(ReadError::Rule("STALE_CLAIM", _))
            ));
            tx.rollback().await.unwrap();
        }

        sqlx::query("UPDATE checklist.attempts SET state='ended' WHERE project_id=$1 AND id='activity-attempt'")
            .bind(PROJECT).execute(&case.db.pool).await.unwrap();
        let start_next = async || {
            sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation)
                VALUES($1,'next-attempt',1,$2,$3,$3,'implementation','active',1)")
                .bind(PROJECT).bind(TICKET).bind(&next.issuer_id).execute(&case.db.pool).await.unwrap();
        };
        let next_facts = Facts {
            target: Some(HealthTarget {
                kind: "attempt".into(),
                id: "next-attempt".into(),
                phase: "implementation".into(),
                session_id: next.issuer_id.clone(),
                generation: 1,
            }),
            progress: Some(Progress {
                at: (start + Duration::seconds(901)).unix_timestamp(),
                clock: "ticket_attempt".into(),
                token: "checkpoint-2".into(),
            }),
        };
        let queued = Facts {
            target: None,
            progress: None,
        };
        let (facts, attempt, status) = if handoff {
            start_next().await;
            (&next_facts, Some("next-attempt"), "active")
        } else {
            (&queued, None, "queued")
        };
        let outcome = if !handoff && observe_first {
            "ticket_queued"
        } else {
            "fresh_claim_or_handoff_required"
        };
        let set_status = async |attempt: Option<&str>, status: &str| {
            sqlx::query(
                "UPDATE checklist.tickets SET active_attempt_id=$3,status_id=$4,revision=revision+1
                         WHERE project_id=$1 AND id=$2",
            )
            .bind(PROJECT)
            .bind(TICKET)
            .bind(attempt)
            .bind(status)
            .execute(&case.db.pool)
            .await
            .unwrap();
        };
        set_status(attempt, status).await;
        if observe_first {
            observe(facts, 902).await;
        }
        let reply = async |facts: &Facts| {
            let state = get(facts).await;
            answer(
                &case,
                &agent,
                facts,
                &json!({"task_id":TICKET,"request_id":request,
                "expected_revision":state["revision"],"progress":"Late progress fixture"}),
            )
            .await
        };
        let first = reply(facts).await;
        let open: Option<String> = sqlx::query_scalar(
            "SELECT details #>> '{work_health,open,id}' FROM checklist.tickets WHERE project_id=$1 AND id=$2",
        ).bind(PROJECT).bind(TICKET).fetch_one(&case.db.pool).await.unwrap();
        assert_eq!(open, None);
        observe(facts, 903).await;
        let terminal = async || {
            sqlx::query_as::<_, (String, i64, i64)>(
            "SELECT details->'health_request'->>'outcome',revision::bigint,
                    (SELECT count(*) FROM checklist.messages n WHERE n.project_id=$1 AND n.task_id=$2
                     AND n.body LIKE 'Work health check ' || $3::text || ' ended with outcome %.')
             FROM checklist.messages WHERE project_id=$1 AND task_id=$2 AND id=$3",
        ).bind(PROJECT).bind(TICKET).bind(request).fetch_one(&case.db.pool).await.unwrap()
        };
        let closed = terminal().await;
        assert_eq!(
            closed,
            (outcome.into(), 2, 1),
            "handoff={handoff}, observe_first={observe_first}"
        );
        assert_eq!(first["outcome"], outcome);
        assert_eq!(first["replayed"].as_bool().unwrap_or(false), observe_first);
        let authority: (Option<String>, String) = sqlx::query_as(
            "SELECT active_attempt_id::text,status_id::text FROM checklist.tickets WHERE project_id=$1 AND id=$2",
        ).bind(PROJECT).bind(TICKET).fetch_one(&case.db.pool).await.unwrap();
        assert_eq!(authority, (attempt.map(str::to_owned), status.into()));

        if !handoff {
            start_next().await;
            set_status(Some("next-attempt"), "active").await;
            observe(&next_facts, 904).await;
        }
        observe(&next_facts, 1801).await;
        let before = get(&next_facts).await;
        assert!(before["request_id"].is_string());
        assert_ne!(before["request_id"], request);
        let replay = reply(&next_facts).await;
        assert_eq!(
            replay,
            json!({"request_id":request,"outcome":outcome,"replayed":true})
        );
        assert_eq!(get(&next_facts).await, before);
        assert_eq!(terminal().await, closed);
        if !handoff {
            let order = if observe_first {
                "observation_first"
            } else {
                "reply_first"
            };
            queued_orders[order] = json!({
                "returned_outcome": first["outcome"], "stored_outcome": closed.0,
                "first_replayed": first["replayed"].as_bool().unwrap_or(false),
                "terminal_notices": closed.2, "later_request_kept": true
            });
        }
    }
    queued_orders
}

async fn answer(case: &Case, agent: &Credentials, facts: &Facts, args: &Value) -> Value {
    let proof = case
        .db
        .service
        .mint(&agent.access_token, Audience::Agent)
        .await
        .unwrap();
    let id = proof.command_id.to_string();
    let mutation = checklist_store::identity::Mutation {
        command_id: &id,
        admission: Some(proof.proof()),
        signature: None,
    };
    let receipt = checklist_api::activity::submit_health_response(
        &case.db.service,
        &agent.access_token,
        facts,
        PROJECT,
        TICKET,
        args,
        mutation,
    )
    .await
    .unwrap();
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => value,
        other => panic!("unexpected work-health receipt: {other:?}"),
    }
}

async fn next_event_page(body: &mut BodyDataStream) -> String {
    let bytes = timeout(WallDuration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn event_names(wire: &str) -> Vec<&str> {
    wire.lines()
        .filter_map(|line| line.strip_prefix("event: "))
        .collect()
}

pub async fn empty_replay_sends_ready_for_both_cursor_forms() {
    let case = Case::new().await;
    let auth = case.owner();
    let (wakes, receiver) = watch::channel(());
    let events = Events::new(case.db.store.clone(), case.key.clone(), receiver);
    for reconnect in [false, true] {
        let (cursor, ()) = case
            .db
            .store
            .activity_bootstrap(&auth, &case.key, async |_, _| Ok(()))
            .await
            .unwrap();
        let mut headers = HeaderMap::new();
        if reconnect {
            headers.insert("last-event-id", HeaderValue::from_str(&cursor).unwrap());
        }
        let response = events
            .response(auth.clone(), &headers, (!reconnect).then_some(&cursor))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body().into_data_stream();
        let ready = next_event_page(&mut body).await;
        assert_eq!(event_names(&ready), ["ready"]);
        let ids = frame_ids(&ready);
        assert_eq!(ids.len(), 1);
        let at_frontier = case
            .db
            .store
            .activity_events(&auth, &case.key, Start::Live(ids[0]))
            .await
            .unwrap();
        assert!(at_frontier.caught_up && at_frontier.body.is_empty());

        append(&case.db.pool, [Draft::ticket("live", FEB)]).await;
        wakes.send_replace(());
        let live = next_event_page(&mut body).await;
        assert_eq!(event_names(&live), ["change"]);
        assert_eq!(changes(&live)[0]["kind"], "live");
    }
}

pub async fn paged_replay_sends_ready_at_the_frontier() {
    let case = Case::new().await;
    let agent = case.agent().await;
    let auth = Authority::new(&case.db, &agent);
    let (cursor, ()) = case
        .db
        .store
        .activity_bootstrap(&auth, &case.key, async |_, _| Ok(()))
        .await
        .unwrap();
    append(
        &case.db.pool,
        (0..200).map(|_| Draft::ticket("first-page", FEB)).chain([
            Draft::ticket("last-visible", FEB),
            Draft {
                project: OTHER_PROJECT,
                ..Draft::ticket("withheld", FEB)
            },
        ]),
    )
    .await;
    let (_wakes, receiver) = watch::channel(());
    let events = Events::new(case.db.store.clone(), case.key.clone(), receiver);
    let response = events
        .response(auth.clone(), &HeaderMap::new(), Some(&cursor))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    let first = next_event_page(&mut body).await;
    assert_eq!(event_names(&first), vec!["change"; 200]);
    let last = next_event_page(&mut body).await;
    assert_eq!(event_names(&last), ["change", "checkpoint", "ready"]);
    assert_eq!(changes(&last)[0]["kind"], "last-visible");
    let ids = frame_ids(&last);
    assert_eq!(ids.len(), 3);
    assert_ne!(ids[0], ids[2]);
    assert_eq!(ids[1], ids[2]);
    let ready_cursor = ids[2];
    let at_frontier = case
        .db
        .store
        .activity_events(&auth, &case.key, Start::Live(ready_cursor))
        .await
        .unwrap();
    assert!(at_frontier.caught_up && at_frontier.body.is_empty());
    assert_eq!(
        code(
            case.db
                .store
                .activity_events(&case.owner(), &case.key, Start::Resume(ready_cursor))
                .await
        ),
        "CURSOR_RESET"
    );
}

pub async fn reset_before_the_frontier_closes_without_ready() {
    let case = Case::new().await;
    let auth = case.owner();
    let (cursor, ()) = case
        .db
        .store
        .activity_bootstrap(&auth, &case.key, async |_, _| Ok(()))
        .await
        .unwrap();
    append(
        &case.db.pool,
        (0..201).map(|_| Draft::ticket("replay", FEB)),
    )
    .await;
    let (_wakes, receiver) = watch::channel(());
    let events = Events::new(case.db.store.clone(), case.key.clone(), receiver);
    let response = events
        .response(auth, &HeaderMap::new(), Some(&cursor))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    let first = next_event_page(&mut body).await;
    assert_eq!(event_names(&first), vec!["change"; 200]);

    sqlx::query("UPDATE checklist.installation SET event_window_epoch=event_window_epoch+1")
        .execute(&case.db.pool)
        .await
        .unwrap();
    let reset = next_event_page(&mut body).await;
    assert_eq!(event_names(&reset), ["reset"]);
    assert!(frame_ids(&reset).is_empty());
    assert!(
        timeout(WallDuration::from_secs(2), body.next())
            .await
            .unwrap()
            .is_none()
    );
}

pub async fn listener_gap_uses_durable_catch_up() {
    let case = Case::new().await;
    let auth = case.owner();
    let (_wakes, receiver) = watch::channel(());
    let events = Events::new(case.db.store.clone(), case.key.clone(), receiver);
    let response = events.response(auth, &HeaderMap::new(), None).await;
    let mut body = response.into_body().into_data_stream();
    let ready = timeout(WallDuration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(ready.starts_with(b"event: ready\n"));
    // Commit directly to the fixture journal without invoking the watch sender.
    append(&case.db.pool, [Draft::ticket("missed-notice", FEB)]).await;
    let update = timeout(WallDuration::from_secs(18), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        changes(std::str::from_utf8(&update).unwrap())[0]["kind"],
        "missed-notice"
    );
}

pub async fn scoped_backup_history() {
    let case = Case::new().await;
    let auth = case.owner();
    let backup = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at,verified_at,details)
        VALUES($1,1,'complete',$2,$2,$3)",
    )
    .bind(backup.to_string())
    .bind(FEB)
    .bind(json!({"command_id":"historical-command",
            "captured_at":"2024-02-01T00:00:00Z","private_locator":"operator-only"}))
    .execute(&case.db.pool)
    .await
    .unwrap();
    let mut tx = case.db.pool.begin().await.unwrap();
    sqlx::query("UPDATE checklist.installation SET event_head=3")
        .execute(&mut *tx)
        .await
        .unwrap();
    for (seq, project, data) in [
        (
            1_i64,
            None,
            json!({"origin":"human_ui","project_ids":[OTHER_PROJECT],"operation_id":backup}),
        ),
        (
            2_i64,
            None,
            json!({"origin":"human_ui","project_ids":[PROJECT],"operation_id":backup,"private_locator":"remove"}),
        ),
        (
            3_i64,
            Some(PROJECT),
            json!({"origin":"agent","reason":"scoped backup"}),
        ),
    ] {
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO checklist.event_ids(id,seq,occurred_at) VALUES($1,$2,$3)")
            .bind(&id)
            .bind(seq)
            .bind(FEB)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO checklist.events(seq,id,occurred_at,project_id,entity_id,actor,kind,
                     entity_kind,entity_revision,visibility,payload)
             VALUES($1,$2,$3,$4,$4,'fixture-actor','backup_created','project',1,'project',$5)",
        )
        .bind(seq)
        .bind(id)
        .bind(FEB)
        .bind(project)
        .bind(data)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    let lead = case
        .history_page(
            &auth,
            HistoryQuery {
                project: PROJECT,
                subject: HistorySubject::Backup,
                after: None,
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert!(lead.has_more);
    assert_eq!(lead.events.len(), 1);
    let data = &lead.events[0]["data"];
    assert_eq!(data["command_id"], "historical-command");
    assert_eq!(data["captured_at"], "2024-02-01T00:00:00Z");
    assert!(data["verified_at"].is_string());
    assert!(data.get("private_locator").is_none() && data.get("project_ids").is_none());
    let rest = case
        .history_page(
            &auth,
            HistoryQuery {
                project: PROJECT,
                subject: HistorySubject::Backup,
                after: Some(&lead.next_cursor),
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert!(!rest.has_more);
    assert_eq!(rest.events[0]["data"]["reason"], "scoped backup");
    assert_eq!(
        read_code(
            case.history_page(
                &auth,
                HistoryQuery {
                    project: OTHER_PROJECT,
                    subject: HistorySubject::Backup,
                    after: Some(&lead.next_cursor),
                    limit: Some(1)
                }
            )
            .await
        ),
        "CURSOR_RESET"
    );
}
