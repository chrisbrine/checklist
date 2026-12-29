//! Helper assertions for CL-1006 AC1 and AC2 live PG 19 regression tests.

use super::identity_fixture::{Fixture, Key, PROJECT, machine_approval, native_binding};
use super::query_counter::CountedPg;
use super::sql_inventory::{Cl1006Hooks, seed_project};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_admission::{ReceiptBody, Terminal};
use checklist_store_communication_service::communication::{
    PendingSelection, inbox, pending_notes,
};
use checklist_store_identity::CredentialIdentity as Subject;
use checklist_store_media_authoring::{
    self as media,
    lists::{PageAccess, SnapshotStorage},
};
use checklist_store_project_service::projects::{self, Context, Read, ReadState};
use checklist_store_projects::Actor;
use ring::hmac;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};

macro_rules! binds { ($q:expr, $($v:expr),+ $(,)?) => { $q$(.bind($v))+ }; }

async fn seed_media_round(conn: &mut PgConnection, auth: &media::Admission) -> String {
    let schema = json!({"schema_version":1,"id":"t","name":"Story","fields":[],
        "slots":[{"id":"text","kind":"text","required":true}],
        "layout":{"kind":"text_compare","primary_slot_id":"text","review_in_draft":true}});
    let ty_args = json!({"title":"Story","schema":schema});
    let ty = media::execute(conn, media::Method::TypeCreate, PROJECT, &ty_args, auth)
        .await
        .unwrap();
    let adopt = json!({"type_id":ty["id"],"expected_revision":1,
        "type_revision_id":ty["draft_revision_id"],"observed_type_token":ty["observed_type_token"]});
    media::execute(conn, media::Method::TypeAdopt, PROJECT, &adopt, auth)
        .await
        .unwrap();
    let rargs = json!({"type_id":ty["id"],"title":"Batch round"});
    let round = media::execute(conn, media::Method::RoundCreate, PROJECT, &rargs, auth)
        .await
        .unwrap();
    let rid = round["id"].as_str().unwrap().to_owned();
    for i in 0..15 {
        let a = json!({"round_id":rid,"title":format!("Item {i:02}")});
        media::execute(conn, media::Method::ItemCreate, PROJECT, &a, auth)
            .await
            .unwrap();
    }
    rid
}

pub(super) async fn verify_media_authoring_batch(counted: &mut CountedPg) {
    let auth = media::Admission {
        binding: json!(["owner", "cl1006"]),
        principal: "owner".into(),
        issuer: "owner-1".into(),
        owner: true,
        proof: None,
        key: hmac::Key::new(hmac::HMAC_SHA256, &[9u8; 32]),
    };
    let rid = seed_media_round(&mut counted.conn, &auth).await;
    let mut access = PageAccess {
        auth: &auth,
        snapshots: SnapshotStorage::ReadOnly,
    };
    counted.reset();
    let p5 = media::reads::read(
        &mut counted.conn,
        media::Method::ItemPage,
        PROJECT,
        &json!({"round_id":rid,"limit":5}),
        &mut access,
    )
    .await
    .unwrap();
    let q5 = counted.queries();
    counted.reset();
    let p15 = media::reads::read(
        &mut counted.conn,
        media::Method::ItemPage,
        PROJECT,
        &json!({"round_id":rid,"limit":15}),
        &mut access,
    )
    .await
    .unwrap();
    let q15 = counted.queries();
    let lens = (
        p5["rows"].as_array().unwrap().len(),
        p15["rows"].as_array().unwrap().len(),
    );
    assert_eq!(lens, (5, 15));
    assert_eq!(p5["rows"][0]["title"], p15["rows"][0]["title"]);
    assert_eq!(q5, q15, "media-authoring must be O(1): 5->{q5}, 15->{q15}");
    assert!(q15 <= 12, "expected <=12 queries for 15 items, got {q15}");
    println!("CL-1006 AC1 media_item_page: 5 items={q5} queries, 15 items={q15} queries");
}

async fn seed_multi_project_deliveries(pool: &PgPool, session: &str) -> Vec<String> {
    let mut pids = vec![PROJECT.to_owned()];
    let sp_sql = "INSERT INTO checklist.session_projects(project_id,session_id,generation,status,inbox_ordinal) \
        VALUES($1,$2,1,'active',$3) ON CONFLICT DO NOTHING";
    for i in 1i64..8 {
        let pid = format!("cl1006-p{i}");
        seed_project(pool, &pid, &format!("P{i}")).await;
        binds!(sqlx::query(sp_sql), &pid, session, i)
            .execute(pool)
            .await
            .unwrap();
        pids.push(pid);
    }
    let m_sql = "INSERT INTO checklist.messages(project_id,id,revision,author,author_kind,origin,\
        kind,effective_audience,body,created_at) VALUES($1,$2,1,'system','system','agent',\
        'note','all','fixture note',clock_timestamp()+($3::int*interval '1 ms'))";
    let d_sql = "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,\
        recipient_session_id,recipient_generation,state,external_outcome,created_at) \
        VALUES($1,$2,1,$3,$4,1,'queued','never_dispatched',clock_timestamp()+($5::int*interval '1 ms'))";
    for (idx, pid) in pids.iter().enumerate() {
        let ms = i32::try_from(idx).unwrap();
        let (did, mid) = (format!("d-{idx}"), format!("m-{idx}"));
        binds!(sqlx::query(m_sql), pid, &mid, ms)
            .execute(pool)
            .await
            .unwrap();
        binds!(sqlx::query(d_sql), pid, did, mid, session, ms)
            .execute(pool)
            .await
            .unwrap();
    }
    pids
}

fn pending_sel(eligible_projects: &[String]) -> PendingSelection<'_> {
    PendingSelection {
        explicit_project: None,
        eligible_projects,
        designated: false,
        cursor_key: None,
    }
}

pub(super) async fn verify_pending_notes_and_inbox(f: &Fixture, counted: &mut CountedPg) {
    let key = Key::new();
    let mut app = machine_approval(Permission::Write);
    app.workspaces[0].capabilities = ["session_inbox".into(), "message_ack".into()].into();
    let machine = f.enroll_approved_machine("cl1006-m1", &key, app).await;
    let mut bind = native_binding();
    bind.capabilities = ["session_inbox".into(), "message_ack".into()].into();
    let agent = f.agent(&key, &machine, &bind).await;
    let pids = seed_multi_project_deliveries(&f.pool, &agent.issuer_id).await;
    let caller = Subject {
        audience: Audience::Agent,
        id: agent.issuer_id,
        principal: "worker".into(),
        generation: 1,
        epoch: 1,
    };
    counted.reset();
    let r1 = pending_notes(&mut counted.conn, &caller, pending_sel(&pids[..1]))
        .await
        .unwrap()
        .unwrap();
    let q1 = counted.queries();
    counted.reset();
    let r8 = pending_notes(&mut counted.conn, &caller, pending_sel(&pids))
        .await
        .unwrap()
        .unwrap();
    let q8 = counted.queries();
    let counts = (
        r1["items"].as_array().unwrap().len(),
        r8["items"].as_array().unwrap().len(),
    );
    assert_eq!(counts, (1, 8));
    assert_eq!(q1, q8, "pending_notes must be O(1): 1->{q1}, 8->{q8}");
    assert!(
        q8 <= 5,
        "expected <=5 queries for 8p pending_notes, got {q8}"
    );
    counted.reset();
    let raw = inbox(&mut counted.conn, &caller, None, &pids, false, vec![])
        .await
        .unwrap();
    let q_in = counted.queries();
    let parsed: Value = serde_json::from_str(raw.get()).unwrap();
    assert_eq!(parsed["deliveries"].as_array().unwrap().len(), 8);
    assert!(
        q_in <= 5,
        "expected <=5 queries for 8p Inbox::scan, got {q_in}"
    );
    println!("CL-1006 AC1 pending_notes(1p={q1}, 8p={q8}), Inbox::scan(8p={q_in})");
}

fn unwrap_inline(outcome: Terminal) -> Value {
    match outcome {
        Terminal::Success(ReceiptBody::Inline(v)) => v,
        other => panic!("expected inline success, got {other:?}"),
    }
}

pub(super) async fn seed_targets(pool: &PgPool, todo: &str, epic: &str) -> Vec<String> {
    let sql = "INSERT INTO checklist.tickets(project_id,id,revision,key,epic_id,title,status_id,\
        priority,kind,readiness,archived,trashed,purged) \
        VALUES($1,$2,1,$3,$4,$5,$6,'normal','work','ready',false,false,false)";
    let mut ids = Vec::new();
    for i in 0..12 {
        let tid = format!("t-tgt-{i:02}");
        let (k, t) = (format!("ID-{}", 100 + i), format!("Target {i}"));
        binds!(sqlx::query(sql), PROJECT, &tid, k, epic, t, todo)
            .execute(pool)
            .await
            .unwrap();
        ids.push(tid);
    }
    ids
}

async fn verify_create_with_links(
    counted: &mut CountedPg,
    ids: &[String],
    epic: &str,
    ctx: Context<'_>,
) -> (Value, usize) {
    let links: Vec<Value> = ids
        .iter()
        .map(|t| json!({"target_task_id":t,"relation":"depends_on","required":true}))
        .collect();
    let c2 = json!({"title":"Linked2","brief":"Has 2 links","readiness":"ready","epic_id":epic,"links":&links[..2]});
    counted.reset();
    let r2 = projects::execute(&mut counted.conn, "task_create", Some(PROJECT), &c2, ctx)
        .await
        .unwrap();
    let _ = unwrap_inline(r2.outcome);
    let q_c2 = counted.queries();
    let c12 = json!({"title":"Linked","brief":"Has 12 links","readiness":"ready","epic_id":epic,"links":links});
    counted.reset();
    let res = projects::execute(&mut counted.conn, "task_create", Some(PROJECT), &c12, ctx)
        .await
        .unwrap();
    let created = unwrap_inline(res.outcome);
    let q_create = counted.queries();
    assert_eq!(created["links"].as_array().unwrap().len(), 12);
    assert!(
        q_create <= 32 && q_create.saturating_sub(q_c2) <= 10,
        "insert_links must be O(1): 2 links={q_c2}, 12 links={q_create}"
    );
    (created, q_create)
}

pub(super) async fn verify_links_and_bulk(counted: &mut CountedPg, ids: &[String], epic: &str) {
    let actor = Actor {
        principal: "owner".into(),
        issuer: "owner-1".into(),
        generation: 1,
        key_version: 1,
        proof: None,
        command_id: "cmd-cl1006".into(),
    };
    let hooks = Cl1006Hooks;
    let ctx = Context {
        actor: &actor,
        origin: None,
        hooks: &hooks,
    };
    let (created, q_create) = verify_create_with_links(counted, ids, epic, ctx).await;
    let (grants, key) = (vec![(PROJECT.to_owned(), 1)], [3u8; 32]);
    let state = ReadState {
        owner: true,
        grants: &grants,
        binding: json!(["owner"]),
        key: &key,
    };
    counted.reset();
    let read_req = Read::Relations(PROJECT, created["id"].as_str());
    let rels = projects::read(&mut counted.conn, read_req, &json!({}), &state)
        .await
        .unwrap();
    let q_rel = counted.queries();
    assert_eq!(rels["relations"].as_array().unwrap().len(), 12);
    assert_eq!(rels["eligibility"]["prerequisites_satisfied"], false);
    assert!(q_rel <= 8, "trimmed relation_list queries={q_rel}");
    let tgts: Vec<Value> = ids
        .iter()
        .take(10)
        .map(|id| json!({"task_id":id,"expected_revision":1}))
        .collect();
    let bargs = json!({"tasks":tgts,"preview":false,"changes":{"kind":"readiness","to":"draft"}});
    counted.reset();
    let bres = projects::execute(
        &mut counted.conn,
        "task_bulk_edit",
        Some(PROJECT),
        &bargs,
        ctx,
    )
    .await
    .unwrap();
    let bulk = unwrap_inline(bres.outcome);
    let q_bulk = counted.queries();
    assert_eq!(bulk["affected_count"], 10);
    println!("CL-1006 AC2 create(12)={q_create}, relation_list={q_rel}, bulk_edit(10)={q_bulk}");
}
