use super::*;
use checklist_store_admission::TransactionWork;

const TASK: &str = "notices";
pub(super) const ORCHESTRATOR: usize = 3;

pub(crate) async fn transfer_notices() {
    let c = Case::new().await;
    c.ticket(PROJECT, TASK, false, false).await;
    seed_orchestration(&c).await;
    let claim = json!({"task_id":TASK,"expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":3}]});
    let pf = c.proof(0, "/shared/notices", "/shared/notices");
    c.command(0, PROJECT, "work_claim", claim, Some(&pf))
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
    let claim = json!({"task_id":TASK,"expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":3}]});
    let root = cmd(&c, ORCHESTRATOR, "work_claim", claim).await;
    let mut del = holder(&root);
    del["child_session_id"] = json!(c.session(1));
    del["lane_scopes"] = json!([{"lane_id":"worker","units":1}]);
    del["brief"] = json!("Run the bounded check");
    let offered = cmd(&c, ORCHESTRATOR, "work_delegate", del).await;
    assert_eq!(offered["brief"], "Run the bounded check");
    let a = json!({"delegation_id":id(&offered)});
    let child = cmd(&c, 1, "work_child_accept", a).await;
    assert_eq!(child["brief"], offered["brief"]);
    let mut h = holder(&child);
    h["target_session_id"] = json!(c.session(2));
    h["summary"] = json!("Continue the delegated work");
    let offer = cmd(&c, 1, "work_handoff_offer", h).await;
    let msg = message_id(&offer, "handoff_offer_notices");
    check_notice(&c, &msg, (2, "recipient"), "handoff").await;
    assert!(inbox_has(&c, ORCHESTRATOR, &msg).await && !inbox_has(&c, 1, &msg).await);
}

pub(crate) async fn holder_note_reaches_live_triage_orchestrator() {
    use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal};
    use checklist_store_runtime::communication::{Author, apply};
    let c = Case::new().await;
    c.ticket(PROJECT, TASK, false, false).await;
    seed_orchestration(&c).await;
    c.claim(0, PROJECT, TASK, None).await.unwrap();
    let take = json!({"task_id":TASK,"expected_revision":2,"reason":"Continue the ticket"});
    cmd(&c, 1, "work_takeover", take).await;
    let mut db = c.fixture.pool.begin().await.unwrap();
    let note = json!({"task_id":TASK,"body":"Progress from the current holder"});
    let who = Author::Worker(c.session(1));
    let sent = apply(&mut db, "message_send", PROJECT, &note, who)
        .await
        .unwrap();
    db.commit().await.unwrap();
    let CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(reply))) = sent.outcome
    else {
        panic!("expected a successful note receipt");
    };
    let msg = id(&reply);
    let exp = [(
        c.session(ORCHESTRATOR).to_owned(),
        "triage_orchestrator".to_owned(),
    )];
    assert_eq!(copies(&c, msg).await, exp);
    assert!(inbox_has(&c, ORCHESTRATOR, msg).await && !inbox_has(&c, 1, msg).await);
}

pub(crate) async fn self_takeover_moves_to_holders_triage() {
    let c = Case::new().await;
    c.ticket(PROJECT, TASK, false, true).await;
    seed_orchestration(&c).await;
    let initial = c.claim(0, PROJECT, TASK, None).await.unwrap();
    let g: i64 = c.agents[0].session.issuer_generation.parse().unwrap();
    let sql = "WITH triage AS (INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES($1,'holder-triage','ID-T2',1,'Holder Triage') RETURNING id)
         INSERT INTO checklist.triage_orchestrations(project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at)
         SELECT $1,'holder-orchestration',1,id,$2,$3,'active',clock_timestamp() FROM triage";
    let q = sqlx::query(sql).bind(PROJECT).bind(c.session(0)).bind(g);
    q.execute(&c.fixture.pool).await.unwrap();
    let rev = &initial["task"]["revision"];
    let take =
        json!({"task_id":TASK,"expected_revision":rev,"reason":"Recover the implementation claim"});
    let taken = cmd(&c, 0, "work_takeover", take).await;
    assert_eq!(
        taken["task"]["planned_assignee"]["session_id"],
        c.session(1)
    );
    let q = "SELECT triage_id::text,exit_reason FROM checklist.triage_memberships WHERE project_id=$1 AND task_id=$2 ORDER BY joined_at";
    let mems: Vec<(String, Option<String>)> = sqlx::query_as(q)
        .bind(PROJECT)
        .bind(TASK)
        .fetch_all(&c.fixture.pool)
        .await
        .unwrap();
    let exp = [
        ("triage".into(), Some("other_orchestrator".into())),
        ("holder-triage".into(), None),
    ];
    assert_eq!(mems, exp);
}

async fn check_takeover(c: &Case) -> Value {
    let args = json!({"task_id":TASK,"expected_revision":2,"reason":"Earlier holder stopped"});
    let taken = command_work(c, 1, "work_takeover", args).await;
    let notices = taken.outcome["takeover_notices"].as_array().unwrap();
    assert_eq!(notices.len(), 2);
    let h = notices[0]["message_id"].as_str().unwrap();
    let o = notices[1]["message_id"].as_str().unwrap();
    assert_queued_once(&taken, h);
    assert_queued_once(&taken, o);
    check_single_copy(c, h, (0, "holder"), "takeover").await;
    check_single_copy(c, o, (ORCHESTRATOR, "triage_orchestrator"), "takeover").await;
    assert!(
        message_body(c, h)
            .await
            .contains("Your claim ended. Stop changing its files")
    );
    assert_observer_text(
        &message_body(c, o).await,
        "reassigned to a new holder session",
    );
    assert!(!inbox_has(c, ORCHESTRATOR, h).await && !inbox_has(c, 0, o).await);
    taken.outcome
}
fn assert_queued_once(w: &TransactionWork<Value>, msg: &str) {
    let f = |e: &&checklist_store_events::EventDraft| {
        e.kind == "message_delivery_queued" && e.payload["message_id"] == msg
    };
    assert_eq!(w.events.iter().filter(f).count(), 1);
}
pub(super) fn assert_observer_text(body: &str, expected: &str) {
    assert!(body.contains(expected), "{body}");
    let stop = body.contains("Your claim ended") || body.contains("Stop changing its files");
    assert!(!stop, "{body}");
}
async fn check_offer(c: &Case, taken: &Value) -> Value {
    let mut args = holder(taken);
    args["target_session_id"] = json!(c.session(2));
    args["summary"] = json!("Ready to continue");
    let offer = cmd(c, 1, "work_handoff_offer", args).await;
    let msg = message_id(&offer, "handoff_offer_notices");
    check_notice(c, &msg, (2, "recipient"), "handoff").await;
    offer
}
async fn check_accept(c: &Case, offer: &Value) {
    let accepted = cmd(c, 2, "work_handoff_accept", json!({"offer_id":id(offer)})).await;
    let msg = message_id(&accepted, "handoff_notices");
    check_notice(c, &msg, (1, "holder"), "handoff").await;
    assert!(accepted.get("transfer_notice").is_none());
}
async fn check_notice(c: &Case, msg: &str, (agent, role): (usize, &str), marker: &str) {
    let o = (
        c.session(ORCHESTRATOR).to_owned(),
        "triage_orchestrator".to_owned(),
    );
    let exp = [(c.session(agent).to_owned(), role.to_owned()), o];
    assert_eq!(copies(c, msg).await, exp);
    assert_eq!(protected_marker(c, msg).await, (marker.to_owned(), false));
    assert!(inbox_has(c, agent, msg).await);
}
pub(super) async fn check_single_copy(c: &Case, msg: &str, (a, role): (usize, &str), m: &str) {
    assert_eq!(
        copies(c, msg).await,
        [(c.session(a).to_owned(), role.to_owned())]
    );
    assert_eq!(protected_marker(c, msg).await, (m.to_owned(), false));
    assert!(inbox_has(c, a, msg).await);
}
pub(super) async fn message_body(c: &Case, msg: &str) -> String {
    let q = "SELECT body FROM checklist.messages WHERE project_id=$1 AND id=$2";
    sqlx::query_scalar(q)
        .bind(PROJECT)
        .bind(msg)
        .fetch_one(&c.fixture.pool)
        .await
        .unwrap()
}
pub(super) async fn cmd(c: &Case, agent: usize, method: &str, args: Value) -> Value {
    c.command(agent, PROJECT, method, args, None).await.unwrap()
}
async fn seed_orchestration(c: &Case) {
    seed_orchestration_for(c, TASK, "member").await;
}
pub(super) async fn seed_orchestration_for(c: &Case, task: &str, mem_id: &str) {
    let g: i64 = c.agents[ORCHESTRATOR]
        .session
        .issuer_generation
        .parse()
        .unwrap();
    let t = "INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,'triage','ID-T1',1,'Notices')";
    sqlx::query(t)
        .bind(PROJECT)
        .execute(&c.fixture.pool)
        .await
        .unwrap();
    add_triage_member(c, task, mem_id).await;
    let o = "INSERT INTO checklist.triage_orchestrations(project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at) VALUES($1,'orchestration',1,'triage',$2,$3,'active',clock_timestamp())";
    let q = sqlx::query(o)
        .bind(PROJECT)
        .bind(c.session(ORCHESTRATOR))
        .bind(g);
    q.execute(&c.fixture.pool).await.unwrap();
}
pub(super) async fn add_triage_member(c: &Case, task: &str, mem_id: &str) {
    let q = "INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at) VALUES($1,$2,1,'triage',$3,clock_timestamp())";
    let q = sqlx::query(q).bind(PROJECT).bind(mem_id).bind(task);
    q.execute(&c.fixture.pool).await.unwrap();
}
async fn command_work(c: &Case, actor: usize, method: &str, args: Value) -> TransactionWork<Value> {
    let mut db = c.fixture.pool.begin().await.unwrap();
    let a = &c.agents[actor].session;
    let g = a.issuer_generation.parse().unwrap();
    let s = Subject::Agent {
        session: &a.issuer_id,
        principal: &a.issuer_id,
        generation: g,
    };
    let prep = prepare(&mut db, method, PROJECT, &args, None)
        .await
        .unwrap();
    let work = authority::apply(&mut db, &prep, method, &args, s, None)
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
async fn copies(c: &Case, msg: &str) -> Vec<(String, String)> {
    let q = "SELECT recipient_session_id::text,recipient_role,details ? 'recipient_grant'
         FROM checklist.deliveries WHERE project_id=$1 AND message_id=$2 ORDER BY recipient_role";
    let q = sqlx::query_as::<_, (String, String, bool)>(q)
        .bind(PROJECT)
        .bind(msg);
    let rows = q.fetch_all(&c.fixture.pool).await.unwrap();
    assert!(rows.iter().all(|row| row.2));
    rows.into_iter().map(|(s, r, _)| (s, r)).collect()
}
async fn protected_marker(c: &Case, msg: &str) -> (String, bool) {
    let q = "SELECT details->>'protected_notice',pickup_pending FROM checklist.messages WHERE project_id=$1 AND id=$2";
    sqlx::query_as(q)
        .bind(PROJECT)
        .bind(msg)
        .fetch_one(&c.fixture.pool)
        .await
        .unwrap()
}
async fn inbox_has(c: &Case, agent: usize, msg: &str) -> bool {
    let tok = &c.agents[agent].session.access_token;
    let s = c
        .fixture
        .service
        .authenticate(tok, Audience::Agent)
        .await
        .unwrap();
    let mut db = c.fixture.pool.acquire().await.unwrap();
    let ps = [PROJECT.to_owned()];
    let f = checklist_store_runtime::communication::inbox;
    let raw = f(&mut db, &s, Some(PROJECT), &ps, false, Vec::new())
        .await
        .unwrap();
    let inbox: Value = serde_json::from_str(raw.get()).unwrap();
    let list = inbox["deliveries"].as_array().unwrap();
    list.iter().any(|copy| copy["message_id"] == msg)
}
