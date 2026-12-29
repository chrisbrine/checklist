use super::*;
use checklist_store_admission::TransactionWork;

const TASK: &str = "notices";
const ORCHESTRATOR: usize = 3;

/// Takeover, handoff offer and handoff accept notices use the protected
/// writer: each copy has its grant fence, a queued event and the protected
/// marker, and reaches the recipient's session inbox.
pub(crate) async fn transfer_notices() {
    let c = Case::new().await;
    c.ticket(PROJECT, TASK, false, false).await;
    seed_orchestration(&c).await;
    let claim = json!({"task_id":TASK,"expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":3}]});
    let proof = c.proof(0, "/shared/notices", "/shared/notices");
    c.command(0, PROJECT, "work_claim", claim, Some(&proof))
        .await
        .unwrap();
    let taken = check_takeover(&c).await;
    let offer = check_offer(&c, &taken).await;
    check_accept(&c, &offer).await;
}

pub(crate) async fn child_offer_notifies_root_orchestrator() {
    let c = Case::new().await;
    c.ticket(PROJECT, TASK, false, false).await;
    seed_orchestration(&c).await;
    let root = c.command(
        ORCHESTRATOR, PROJECT, "work_claim",
        json!({"task_id":TASK,"expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":3}]}),
        None,
    ).await.unwrap();
    let mut delegate = holder(&root);
    delegate["child_session_id"] = json!(c.session(1));
    delegate["lane_scopes"] = json!([{"lane_id":"worker","units":1}]);
    delegate["brief"] = json!("Run the bounded check");
    let offered = c
        .command(ORCHESTRATOR, PROJECT, "work_delegate", delegate, None)
        .await
        .unwrap();
    assert_eq!(offered["brief"], "Run the bounded check");
    let child = c
        .command(
            1,
            PROJECT,
            "work_child_accept",
            json!({"delegation_id":id(&offered)}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(child["brief"], offered["brief"]);
    let mut handoff = holder(&child);
    handoff["target_session_id"] = json!(c.session(2));
    handoff["summary"] = json!("Continue the delegated work");
    let offer = c
        .command(1, PROJECT, "work_handoff_offer", handoff, None)
        .await
        .unwrap();
    let message = message_id(&offer, "handoff_offer_notices");
    check_notice(&c, &message, (2, "recipient"), "handoff").await;
    assert!(inbox_has(&c, ORCHESTRATOR, &message).await);
    assert!(!inbox_has(&c, 1, &message).await);
}

pub(crate) async fn holder_note_reaches_live_triage_orchestrator() {
    use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal};
    use checklist_store_runtime::communication::{Author, apply};

    let c = Case::new().await;
    c.ticket(PROJECT, TASK, false, false).await;
    seed_orchestration(&c).await;
    c.claim(0, PROJECT, TASK, None).await.unwrap();
    let take = json!({"task_id":TASK,"expected_revision":2,"reason":"Continue the ticket"});
    c.command(1, PROJECT, "work_takeover", take, None)
        .await
        .unwrap();
    let mut db = c.fixture.pool.begin().await.unwrap();
    let note = json!({"task_id":TASK,"body":"Progress from the current holder"});
    let sent = apply(
        &mut db,
        "message_send",
        PROJECT,
        &note,
        Author::Worker(c.session(1)),
    )
    .await
    .unwrap();
    db.commit().await.unwrap();
    let CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(reply))) = sent.outcome
    else {
        panic!("expected a successful note receipt");
    };
    let message = id(&reply);
    assert_eq!(
        copies(&c, message).await,
        [(
            c.session(ORCHESTRATOR).to_owned(),
            "triage_orchestrator".to_owned()
        )]
    );
    assert!(inbox_has(&c, ORCHESTRATOR, message).await);
    assert!(!inbox_has(&c, 1, message).await);
}

pub(crate) async fn self_takeover_moves_to_holders_triage() {
    let c = Case::new().await;
    c.ticket(PROJECT, TASK, false, true).await;
    seed_orchestration(&c).await;
    let initial = c.claim(0, PROJECT, TASK, None).await.unwrap();
    let generation: i64 = c.agents[0].session.issuer_generation.parse().unwrap();
    sqlx::query(
        "WITH triage AS (
            INSERT INTO checklist.triages(project_id,id,key,revision,name)
            VALUES($1,'holder-triage','ID-T2',1,'Holder Triage') RETURNING id
         )
         INSERT INTO checklist.triage_orchestrations
             (project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at)
         SELECT $1,'holder-orchestration',1,id,$2,$3,'active',clock_timestamp() FROM triage",
    )
    .bind(PROJECT)
    .bind(c.session(0))
    .bind(generation)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    let take = json!({"task_id":TASK,"expected_revision":initial["task"]["revision"],
        "reason":"Recover the implementation claim"});
    let taken = c
        .command(0, PROJECT, "work_takeover", take, None)
        .await
        .unwrap();
    assert_eq!(
        taken["task"]["planned_assignee"]["session_id"],
        c.session(1)
    );
    let memberships: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT triage_id::text,exit_reason FROM checklist.triage_memberships
          WHERE project_id=$1 AND task_id=$2 ORDER BY joined_at",
    )
    .bind(PROJECT)
    .bind(TASK)
    .fetch_all(&c.fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        memberships,
        [
            ("triage".into(), Some("other_orchestrator".into())),
            ("holder-triage".into(), None)
        ]
    );
}

async fn check_takeover(c: &Case) -> Value {
    let args = json!({"task_id":TASK,"expected_revision":2,"reason":"Earlier holder stopped"});
    let taken = command_work(c, 1, "work_takeover", args).await;
    let message = message_id(&taken.outcome, "takeover_notices");
    let queued = taken.events.iter().filter(|event| {
        event.kind == "message_delivery_queued" && event.payload["message_id"] == message
    });
    assert_eq!(queued.count(), 2, "one queued event for each takeover copy");
    check_notice(c, &message, (0, "holder"), "takeover").await;
    taken.outcome
}

async fn check_offer(c: &Case, taken: &Value) -> Value {
    let mut args = holder(taken);
    args["target_session_id"] = json!(c.session(2));
    args["summary"] = json!("Ready to continue");
    let offer = c
        .command(1, PROJECT, "work_handoff_offer", args, None)
        .await
        .unwrap();
    let message = message_id(&offer, "handoff_offer_notices");
    check_notice(c, &message, (2, "recipient"), "handoff").await;
    offer
}

async fn check_accept(c: &Case, offer: &Value) {
    let args = json!({"offer_id":id(offer)});
    let accepted = c
        .command(2, PROJECT, "work_handoff_accept", args, None)
        .await
        .unwrap();
    let message = message_id(&accepted, "handoff_notices");
    check_notice(c, &message, (1, "holder"), "handoff").await;
    assert!(accepted.get("transfer_notice").is_none());
}

/// The explicit recipient and the orchestrator each get one fenced copy of a
/// protected note that is not saved for pickup, and the inbox lists it.
async fn check_notice(c: &Case, message: &str, recipient: (usize, &str), marker: &str) {
    let (agent, role) = recipient;
    let expected = [
        (c.session(agent).to_owned(), role.to_owned()),
        (
            c.session(ORCHESTRATOR).to_owned(),
            "triage_orchestrator".to_owned(),
        ),
    ];
    assert_eq!(copies(c, message).await, expected);
    assert_eq!(
        protected_marker(c, message).await,
        (marker.to_owned(), false)
    );
    assert!(
        inbox_has(c, agent, message).await,
        "the recipient's inbox lists the notice"
    );
}

async fn seed_orchestration(c: &Case) {
    let generation: i64 = c.agents[ORCHESTRATOR]
        .session
        .issuer_generation
        .parse()
        .unwrap();
    for sql in [
        "INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,'triage','ID-T1',1,'Notices')",
        "INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
         VALUES($1,'member',1,'triage',$2,clock_timestamp())",
    ] {
        sqlx::query(sql).bind(PROJECT).bind(TASK).execute(&c.fixture.pool).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations
        (project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at)
        VALUES($1,'orchestration',1,'triage',$2,$3,'active',clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(c.session(ORCHESTRATOR))
    .bind(generation)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
}

/// Apply one command and keep its events, which the journal would write.
async fn command_work(c: &Case, actor: usize, method: &str, args: Value) -> TransactionWork<Value> {
    let mut db = c.fixture.pool.begin().await.unwrap();
    let agent = &c.agents[actor].session;
    let subject = Subject::Agent {
        session: &agent.issuer_id,
        principal: &agent.issuer_id,
        generation: agent.issuer_generation.parse().unwrap(),
    };
    let prepared = prepare(&mut db, method, PROJECT, &args, None)
        .await
        .unwrap();
    let work = authority::apply(&mut db, &prepared, method, &args, subject, None)
        .await
        .unwrap();
    db.commit().await.unwrap();
    work
}

fn message_id(reply: &Value, key: &str) -> String {
    let notices = reply[key].as_array().expect("one transfer notice");
    assert_eq!(notices.len(), 1);
    notices[0]["message_id"].as_str().unwrap().to_owned()
}

/// Each copy as (recipient session, role). Every copy must carry its grant fence.
async fn copies(c: &Case, message: &str) -> Vec<(String, String)> {
    let rows: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT recipient_session_id::text,recipient_role,details ? 'recipient_grant'
         FROM checklist.deliveries WHERE project_id=$1 AND message_id=$2 ORDER BY recipient_role",
    )
    .bind(PROJECT)
    .bind(message)
    .fetch_all(&c.fixture.pool)
    .await
    .unwrap();
    assert!(
        rows.iter().all(|row| row.2),
        "every copy has recipient_grant"
    );
    rows.into_iter()
        .map(|(session, role, _)| (session, role))
        .collect()
}

async fn protected_marker(c: &Case, message: &str) -> (String, bool) {
    sqlx::query_as(
        "SELECT details->>'protected_notice',pickup_pending FROM checklist.messages
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(message)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap()
}

async fn inbox_has(c: &Case, agent: usize, message: &str) -> bool {
    let subject = c
        .fixture
        .service
        .authenticate(&c.agents[agent].session.access_token, Audience::Agent)
        .await
        .unwrap();
    let mut db = c.fixture.pool.acquire().await.unwrap();
    let raw = checklist_store_runtime::communication::inbox(
        &mut db,
        &subject,
        Some(PROJECT),
        &[PROJECT.to_owned()],
        false,
        Vec::new(),
    )
    .await
    .unwrap();
    let inbox: Value = serde_json::from_str(raw.get()).unwrap();
    inbox["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|copy| copy["message_id"] == message)
}
