//! S3a: queued notes follow the same native conversation to its new
//! authorization generation; other conversations get nothing.
use super::*;
use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead};

impl Case {
    /// The same native conversation enrolls again on the same machine.
    async fn reenroll(&mut self, agent: usize) {
        let binding = &self.bindings[agent];
        self.agents[agent] = self.fixture.agent(&self.key, &self.machine, binding).await;
    }

    async fn note_to(&self, agent: usize, body: &str) -> Value {
        self.owner_note(
            json!({"body":body,"recipient":{"kind":"session","session_id":self.sid(agent)}}),
        )
        .await
    }

    async fn inbox_copies(&self, agent: usize, message: &str) -> Vec<Value> {
        let inbox = self.inbox_page(agent).await;
        inbox["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|delivery| delivery["message_id"] == message)
            .cloned()
            .collect()
    }

    async fn inbox_page(&self, agent: usize) -> Value {
        let result = self
            .fixture
            .service
            .communication_read(
                &self.agents[agent].access_token,
                CommunicationRead::Inbox(Some(PROJECT)),
            )
            .await
            .unwrap();
        let CommunicationProjection::Raw(raw) = result else {
            panic!("expected inbox projection");
        };
        serde_json::from_str(raw.get()).unwrap()
    }

    async fn delivery_row(&self, delivery: &str) -> (String, Value) {
        sqlx::query_as::<_, (String, Value)>(
            "SELECT state,details FROM checklist.deliveries WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(delivery)
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap()
    }
}

pub(crate) async fn generation_carry() {
    let mut c = Case::new().await;
    let note = c.note_to(HOLDER, "Carry me").await;
    let other = c.note_to(OTHER, "Other conversation").await;
    let old = c.note_to(HOLDER, "Older unread note").await;
    sqlx::query("UPDATE checklist.messages SET created_at=created_at-interval '8 days' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(id(&old)).execute(&c.fixture.pool).await.unwrap();
    c.reenroll(HOLDER).await;
    let second = first_rotation(&c, &note, &old).await;
    other_conversations(&mut c, &note, &other).await;
    c.reenroll(HOLDER).await;
    let third = second_rotation(&c, &note, &second).await;
    c.worker(HOLDER, "message_ack", json!({"delivery_id":third}))
        .await
        .unwrap();
    c.reenroll(HOLDER).await;
    acknowledged_stays(&c, &note).await;
}

/// Generation 3: still one copy, linked to the generation 2 copy.
async fn second_rotation(c: &Case, note: &Value, second: &str) -> String {
    let copies = c.inbox_copies(HOLDER, id(note)).await;
    let observed =
        json!({"copies":copies.len(),"from_second":copies[0]["resumed_from_delivery_id"]==second});
    assert_eq!(
        observed,
        json!({"copies":1,"from_second":true}),
        "no duplicate"
    );
    id(&copies[0]).to_owned()
}

/// Generation 4: an acknowledged copy is not carried.
async fn acknowledged_stays(c: &Case, note: &Value) {
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.deliveries WHERE project_id=$1 AND message_id=$2",
    )
    .bind(PROJECT)
    .bind(id(note))
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap();
    let inbox = c.inbox_copies(HOLDER, id(note)).await.len();
    assert_eq!(
        json!({"inbox":inbox,"rows":rows}),
        json!({"inbox":0,"rows":3})
    );
}

/// Generation 2: one linked copy; the source is fenced; an 8-day unread note also carries.
async fn first_rotation(c: &Case, note: &Value, old: &Value) -> String {
    let first = id(&note["deliveries"][0]);
    let copies = c.inbox_copies(HOLDER, id(note)).await;
    let copy = &copies[0];
    let (state, details) = c.delivery_row(first).await;
    let old_visible = c.inbox_copies(HOLDER, id(old)).await.len();
    let old_state = c.delivery_row(id(&old["deliveries"][0])).await.0;
    let observed = json!({"copies":copies.len(),"role":copy["recipient_role"],
        "generation":copy["recipient_authorization_generation"],
        "from_first":copy["resumed_from_delivery_id"]==first,"source_state":state,
        "carried_to_copy":details["carried_to_delivery_id"]==copy["id"],
        "fence_reason":details["fence_reason"],"old_visible":old_visible,"old_state":old_state});
    assert_eq!(
        observed,
        json!({"copies":1,"role":"resumed_conversation","generation":"2","from_first":true,
            "source_state":"fenced","carried_to_copy":true,"fence_reason":"generation_rotated",
            "old_visible":1,"old_state":"fenced"})
    );
    id(copy).to_owned()
}

/// Another conversation keeps its own copy; a new one on the machine gets none.
async fn other_conversations(c: &mut Case, note: &Value, other: &Value) {
    let mut fresh = c.bindings[HOLDER].clone();
    fresh.conversation = "communication-fresh".into();
    let agent = c.fixture.agent(&c.key, &c.machine, &fresh).await;
    c.agents.push(agent);
    let observed = json!({"other":c.inbox_copies(OTHER, id(other)).await.len(),
        "fresh":c.inbox_copies(3, id(note)).await.len()});
    assert_eq!(observed, json!({"other":1,"fresh":0}));
}

pub(crate) async fn generation_carry_bound() {
    let mut c = Case::new().await;
    let base = c.note_to(HOLDER, "Bulk").await;
    seed_bulk(&c, id(&base), 400).await;
    c.reenroll(HOLDER).await;
    let carried = carried_at(&c, 2).await;
    assert_eq!(carried, 200);
    assert_eq!(c.delivery_row("bulk-d-400").await.0, "queued");

    check_pending_carry(&c).await;
    check_inbox_carry(&c).await;
}

async fn check_pending_carry(c: &Case) {
    let notice = c
        .fixture
        .service
        .access_handle()
        .with_pending_notes(
            &c.agents[HOLDER].access_token,
            &json!({"project_id":PROJECT}),
            json!({"isError":false,"structuredContent":{}}),
            true,
        )
        .await;
    assert_eq!(
        notice["structuredContent"]["_checklist"]["pending_notes"]["status"],
        "pending_pickup"
    );
    assert_eq!(carried_at(c, 2).await, 400);
    assert_eq!(c.delivery_row("bulk-d-400").await.0, "queued");
}

async fn check_inbox_carry(c: &Case) {
    assert_eq!(c.inbox_copies(HOLDER, "bulk-400").await.len(), 1);
    let (state, details) = c.delivery_row("bulk-d-400").await;
    let repeated = c.inbox_copies(HOLDER, "bulk-400").await;
    let linked = details["carried_to_delivery_id"].as_str();
    assert_eq!(
        (
            state.as_str(),
            repeated.len(),
            linked,
            carried_at(c, 2).await
        ),
        (
            "fenced",
            1,
            repeated.first().and_then(|row| row["id"].as_str()),
            401
        ),
    );
}

pub(crate) async fn carry_lock_timeout_keeps_the_current_inbox() {
    let mut c = Case::new().await;
    let base = c.note_to(HOLDER, "Bulk").await;
    seed_bulk(&c, id(&base), 200).await;
    c.reenroll(HOLDER).await;

    let mut lock = c.fixture.pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut lock, PROJECT)
        .await
        .unwrap();
    assert_carry_observation_unavailable(&c).await;
    assert_current_inbox_with_deferred_carry(&c).await;
    lock.rollback().await.unwrap();
    assert_carry_retried(&c).await;
}

async fn assert_current_inbox_with_deferred_carry(c: &Case) {
    let inbox = c.inbox_page(HOLDER).await;
    let deliveries = inbox["deliveries"].as_array().unwrap();
    assert_eq!(inbox["carry_pending"], true);
    assert_eq!(deliveries.len(), 200);
    assert!(deliveries.iter().all(|delivery| {
        delivery["recipient_authorization_generation"] == "2"
            && delivery["message_id"] != "bulk-200"
    }));
    assert_eq!(c.delivery_row("bulk-d-200").await.0, "queued");
}

async fn assert_carry_retried(c: &Case) {
    let inbox = c.inbox_page(HOLDER).await;
    assert!(inbox.get("carry_pending").is_none());
    assert_eq!(inbox["deliveries"].as_array().unwrap().len(), 201);
    let newly_carried = c.inbox_copies(HOLDER, "bulk-200").await;
    assert_eq!(newly_carried.len(), 1);
    assert_eq!(newly_carried[0]["resumed_from_delivery_id"], "bulk-d-200");
    assert_eq!(c.delivery_row("bulk-d-200").await.0, "fenced");
}

async fn assert_carry_observation_unavailable(c: &Case) {
    let result = c
        .fixture
        .service
        .access_handle()
        .with_pending_notes(
            &c.agents[HOLDER].access_token,
            &json!({"project_id":PROJECT}),
            json!({"isError":false,"structuredContent":{"ok":true}}),
            true,
        )
        .await;
    let data = &result["structuredContent"];
    assert_eq!(result["isError"], false);
    assert_eq!(data["ok"], true);
    assert_eq!(data["_checklist"]["pending_notes"]["status"], "unavailable");
}

pub(crate) async fn carry_preserves_grant_fence() {
    let mut c = Case::new().await;
    let fenced = c.note_to(HOLDER, "Old capability grant").await;
    edit_capabilities(&c).await;
    assert!(c.inbox_copies(HOLDER, id(&fenced)).await.is_empty());
    let eligible = c.note_to(HOLDER, "Replacement capability grant").await;
    assert_eq!(c.inbox_copies(HOLDER, id(&eligible)).await.len(), 1);
    c.reenroll(HOLDER).await;
    let fenced = c.inbox_copies(HOLDER, id(&fenced)).await;
    let eligible = c.inbox_copies(HOLDER, id(&eligible)).await;
    assert_eq!(
        (fenced.len(), eligible.len(), carried_at(&c, 2).await),
        (0, 1, 1)
    );
}

async fn edit_capabilities(c: &Case) {
    let capabilities = json!(["full"]);
    let issuer = &c.machine.issuer_id;
    let signed = sign_command(
        &c.fixture,
        "POST /v1/auth/issuers/{issuer_id}/grants",
        None,
        &json!({"issuer_id":issuer,"capabilities":capabilities}),
    )
    .await;
    let receipt = c
        .fixture
        .service
        .access_handle()
        .replace_machine_grants(
            &c.fixture.owner.access_token,
            signed.mutation(),
            issuer,
            ["full".to_owned()].into(),
            None,
        )
        .await
        .unwrap();
    let edited = unpack(&c.fixture.pool, Ok(receipt)).await.unwrap();
    assert_eq!(edited["changed"], true);
}

/// Queue one copy for each new note, newest last.
async fn seed_bulk(c: &Case, base: &str, count: i32) {
    sqlx::query(
        "INSERT INTO checklist.messages SELECT (jsonb_populate_record(NULL::checklist.messages,
            to_jsonb(m) || jsonb_build_object('id','bulk-'||n,'storage_order',nextval('checklist.record_storage_order')))).*
         FROM checklist.messages m, generate_series(1,$3) n WHERE m.project_id=$1 AND m.id=$2",
    ).bind(PROJECT).bind(base).bind(count).execute(&c.fixture.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.deliveries SELECT (jsonb_populate_record(NULL::checklist.deliveries,
            to_jsonb(d) || jsonb_build_object('id','bulk-d-'||n,'message_id','bulk-'||n,
              'created_at',d.created_at+n*interval '1 millisecond',
              'storage_order',nextval('checklist.record_storage_order')))).*
         FROM checklist.deliveries d, generate_series(1,$3) n WHERE d.project_id=$1 AND d.message_id=$2",
    ).bind(PROJECT).bind(base).bind(count).execute(&c.fixture.pool).await.unwrap();
}

async fn carried_at(c: &Case, generation: i64) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM checklist.deliveries WHERE project_id=$1 AND recipient_session_id=$2
            AND recipient_role='resumed_conversation' AND recipient_generation=$3",
    )
    .bind(PROJECT)
    .bind(c.sid(HOLDER))
    .bind(generation)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap()
}
