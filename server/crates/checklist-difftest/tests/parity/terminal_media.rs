use super::work::{queued_ticket, seed_project};
use crate::{
    assembly::{Assembly, binding, send},
    identity_fixture::{Key, PROJECT},
};
use checklist_store::identity::Credentials;
use reqwest::{Response, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

const ROUTING: &[&str] = &["triage_orchestrate", "group_membership", "session_inbox"];

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled transition"
)]
async fn cancellation_routes_the_warning_before_the_ticket_leaves_triage() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    canceled_statuses(&server).await;
    let ticket = queued_ticket(&server, "Cancel with current orchestrator").await;
    let other = queued_ticket(&server, "Linked ticket without an orchestrator").await;
    let (key, machine) = server.machine(ROUTING).await;
    let (lead, triage) =
        orchestrate(&server, &machine, &key, &ticket, "current-orchestrator").await;
    let round = linked_draft(&server, &ticket).await;
    link_pending_item(&server, &round, &other).await;

    let first = owner(
        &server,
        "task_transition",
        json!({"task_id":ticket,"expected_revision":task_revision(&server, &ticket).await,"action":"cancel","reason":"Synthetic cancellation"}),
    )
    .await;
    assert_eq!(first["status_category"], "canceled");
    let body = "is canceled; change its ticket links";
    let routed = warning(&server, &ticket, body, Some((&lead, &triage))).await;
    let pickup = warning(&server, &other, body, None).await;
    let live_memberships: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.triage_memberships
         WHERE project_id=$1 AND task_id=$2 AND exited_at IS NULL",
    )
    .bind(PROJECT)
    .bind(&ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(live_memberships, 0);
    let state = round_state(&server, &round).await;
    assert_eq!(state, "draft");
    if let Some(swift) = crate::assembly::reference::paired("3Gc-terminal") {
        assert_eq!(
            json!({"round":state,"warnings":[routed,pickup]}),
            swift["canceled"]
        );
    }

    owner(
        &server,
        "task_transition",
        json!({"task_id":ticket,"expected_revision":first["revision"],"action":"cancel","reason":"Repeat the synthetic cancellation"}),
    )
    .await;
    assert_eq!(warning_count(&server, &ticket).await, 1);
    assert_eq!(warning_count(&server, &other).await, 1);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled duplicate command"
)]
async fn supersession_marks_the_media_round_without_closing_it() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "Superseded media ticket").await;
    let target = queued_ticket(&server, "Canonical media ticket").await;
    let round = linked_draft(&server, &ticket).await;
    let result = owner(
        &server,
        "task_link",
        json!({"task_id":ticket,"expected_revision":1,"target_task_id":target,"relation":"duplicate_of"}),
    )
    .await;
    assert_eq!(result["task"]["disposition"], "superseded");
    let pickup = warning(
        &server,
        &ticket,
        "is superseded; change its ticket links",
        None,
    )
    .await;
    let state = round_state(&server, &round).await;
    assert_eq!(state, "draft");
    if let Some(swift) = crate::assembly::reference::paired("3Gc-terminal") {
        assert_eq!(
            json!({"round":state,"warnings":[pickup]}),
            swift["superseded"]
        );
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled status remap worker"
)]
async fn terminal_status_remap_recovers_an_unreported_cancellation() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    canceled_statuses(&server).await;
    let ticket = queued_ticket(&server, "Canceled before terminal hooks existed").await;
    let round = linked_draft(&server, &ticket).await;
    sqlx::query(
        "UPDATE checklist.tickets SET status_id='old-cancel' WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&ticket)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let remapped = owner(
        &server,
        "status_retire",
        json!({"status_id":"old-cancel","expected_revision":1,"remap_target_status_id":"canceled","expected_task_revisions":{ticket.clone():1}}),
    )
    .await;
    assert_eq!(remapped["retired"], true);
    let pickup = warning(
        &server,
        &ticket,
        "is canceled; change its ticket links",
        None,
    )
    .await;
    let state = round_state(&server, &round).await;
    assert_eq!(state, "draft");
    if let Some(swift) = crate::assembly::reference::paired("3Gc-terminal") {
        assert_eq!(
            json!({"round":state,"warnings":[pickup]}),
            swift["historical-canceled"]
        );
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled status remap and delivery worker"
)]
async fn last_done_preserves_only_the_still_authorized_former_orchestrator() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES ($1,'early-done',1,'Early Done','done',6),($1,'last-done',1,'Last Done','done',7)",
    )
    .bind(PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let first = queued_ticket(&server, "Keeps its former orchestrator's grant").await;
    let stale = queued_ticket(&server, "Former orchestrator receives a newer grant").await;
    let last = queued_ticket(&server, "Last named ticket with no orchestrator").await;
    let round = linked_draft(&server, &first).await;
    link_pending_item(&server, &round, &stale).await;
    link_pending_item(&server, &round, &last).await;
    let (key, machine) = server.machine(ROUTING).await;
    let (first_lead, first_triage) =
        orchestrate(&server, &machine, &key, &first, "retained-exact").await;
    let (stale_lead, _) = orchestrate(&server, &machine, &key, &stale, "retained-stale").await;

    // Simulate already-Done tickets retained before the new hooks ran. A
    // signed same-category remap reconciles them through those real hooks.
    sqlx::query(
        "UPDATE checklist.tickets SET status_id='early-done' WHERE project_id=$1 AND id IN ($2,$3)",
    )
    .bind(PROJECT)
    .bind(&first)
    .bind(&stale)
    .execute(&server.db.pool)
    .await
    .unwrap();
    owner(
        &server,
        "status_retire",
        json!({"status_id":"early-done","expected_revision":1,"remap_target_status_id":"done",
             "expected_task_revisions":{first.clone():task_revision(&server,&first).await,stale.clone():task_revision(&server,&stale).await}}),
    )
    .await;
    assert_eq!(warning_count(&server, &first).await, 0);
    assert_eq!(warning_count(&server, &stale).await, 0);
    let current_routes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.triage_memberships
         WHERE project_id=$1 AND task_id IN ($2,$3) AND exited_at IS NULL",
    )
    .bind(PROJECT)
    .bind(&first)
    .bind(&stale)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(current_routes, 0);
    sqlx::query("UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(&stale_lead.issuer_id).execute(&server.db.pool).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET status_id='last-done' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(&last)
        .execute(&server.db.pool)
        .await
        .unwrap();
    owner(
        &server,
        "status_retire",
        json!({"status_id":"last-done","expected_revision":1,"remap_target_status_id":"done","expected_task_revisions":{last.clone():1}}),
    )
    .await;
    let body = "has 2 undecided items; it stays open";
    let exact = warning(&server, &first, body, Some((&first_lead, &first_triage))).await;
    let stale = warning(&server, &stale, body, None).await;
    let last = warning(&server, &last, body, None).await;
    let state = round_state(&server, &round).await;
    assert_eq!(state, "draft");
    if let Some(swift) = crate::assembly::reference::paired("3Gc-terminal") {
        assert_eq!(
            json!({"round":state,"warnings":[exact,stale,last]}),
            swift["last-done"]
        );
    }
}

async fn link_pending_item(server: &Assembly, round: &Value, ticket: &str) {
    let item = owner(
        server,
        "media_item_create",
        json!({"round_id":round["id"],"title":"Pending item"}),
    )
    .await;
    owner(
        server,
        "media_item_link_task",
        json!({"round_id":round["id"],"item_id":item["id"],"expected_revision":item["revision"],"task_id":ticket}),
    )
    .await;
}

pub(super) async fn linked_draft(server: &Assembly, ticket: &str) -> Value {
    let authoring: Value =
        serde_json::from_str(include_str!("../../fixtures/3Ga/scoped-authoring.json")).unwrap();
    let draft = authoring["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["id"] == "draft")
        .unwrap();
    let kind = owner(server, "media_type_create", draft["params"].clone()).await;
    owner(
        server,
        "media_type_adopt",
        json!({"type_id":kind["id"],"expected_revision":kind["revision"],
            "type_revision_id":kind["draft_revision_id"],"observed_type_token":kind["observed_type_token"]}),
    )
    .await;
    owner(
        server,
        "media_round_create",
        json!({"task_id":ticket,"type_id":kind["id"],"title":"Synthetic linked media"}),
    )
    .await
}

pub(super) async fn round_state(server: &Assembly, round: &Value) -> String {
    sqlx::query_scalar(
        "SELECT state FROM checklist.media_records
         WHERE project_id=$1 AND id=$2 AND family='media_round'",
    )
    .bind(PROJECT)
    .bind(round["id"].as_str().unwrap())
    .fetch_one(&server.db.pool)
    .await
    .unwrap()
}

async fn canceled_statuses(server: &Assembly) {
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES ($1,'canceled',1,'Canceled','canceled',6),
                ($1,'old-cancel',1,'Former canceled status','canceled',7)",
    )
    .bind(PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
}

async fn orchestrate(
    server: &Assembly,
    machine: &Credentials,
    key: &Key,
    ticket: &str,
    conversation: &str,
) -> (Credentials, String) {
    let mut lead = binding("worker", conversation, ROUTING);
    lead.roles.insert("orchestrator".into());
    let lead = server.enroll(machine, key, &lead).await;
    let triage = worker(
        server,
        &lead,
        "triage_orchestrate",
        json!({"action":"start","name":"Terminal media Triage"}),
    )
    .await;
    worker(
        server,
        &lead,
        "group_membership",
        json!({"triage_id":triage["id"],"expected_revision":triage["revision"],
            "changes":[{"task_id":ticket,"expected_task_revision":1,"action":"add"}]}),
    )
    .await;
    (lead, triage["id"].as_str().unwrap().to_owned())
}

async fn worker(server: &Assembly, caller: &Credentials, method: &str, args: Value) -> Value {
    let admission = server.mint(caller).await;
    let reply = send(server.command(method, Some(PROJECT), &args, caller, &admission)).await;
    command_data(server, caller, method, reply).await
}

async fn owner(server: &Assembly, method: &str, args: Value) -> Value {
    let reply = server.owner_command(method, Some(PROJECT), &args).await;
    command_data(server, &server.db.owner, method, reply).await
}

async fn command_data(
    server: &Assembly,
    caller: &Credentials,
    method: &str,
    reply: Response,
) -> Value {
    let (status, result) = server.terminal(caller, Some(PROJECT), reply).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{method}: {}",
        result["error"]["code"]
    );
    result["data"].clone()
}

async fn task_revision(server: &Assembly, ticket: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap()
}

async fn warning(
    server: &Assembly,
    ticket: &str,
    body_fragment: &str,
    expected: Option<(&Credentials, &str)>,
) -> Value {
    let rows: Vec<(String, String, bool, bool, i64)> =
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let rows: Vec<_> = sqlx::query_as(
                    "SELECT m.id,m.body,m.pickup_pending,
                m.author='system' AND m.origin='system' AND m.kind='note'
                    AND COALESCE(m.audience='orchestrator',false) AND NOT m.requires_action,
                (SELECT count(*) FROM checklist.events e WHERE e.project_id=m.project_id
                   AND e.entity_id=m.id AND e.kind='message_saved' AND e.actor='system')
         FROM checklist.messages m WHERE m.project_id=$1 AND m.task_id=$2",
                )
                .bind(PROJECT)
                .bind(ticket)
                .fetch_all(&server.db.pool)
                .await
                .unwrap();
                if !rows.is_empty() {
                    break rows;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("registered worker dispatches the durable terminal warning");
    let [(id, body, pickup, ordinary_warning, saved_events)] = rows.as_slice() else {
        panic!("expected exactly one saved terminal warning for {ticket}");
    };
    assert!(body.contains(body_fragment));
    assert!(*ordinary_warning);
    assert_eq!(*saved_events, 1);
    assert_eq!(*pickup, expected.is_none());
    let recipients: Vec<_> = expected
        .iter()
        .map(|(lead, _)| (*lead, "triage_orchestrator"))
        .collect();
    super::assert_deliveries(server, id, "queued", &recipients).await;
    let routed: Vec<(Option<String>, i64)> = sqlx::query_as(
        "SELECT d.details->>'triage_id',
                (SELECT count(*) FROM checklist.events e WHERE e.project_id=d.project_id
                 AND e.entity_id=d.id AND e.kind='message_delivery_queued')
         FROM checklist.deliveries d WHERE d.project_id=$1 AND d.message_id=$2",
    )
    .bind(PROJECT)
    .bind(id)
    .fetch_all(&server.db.pool)
    .await
    .unwrap();
    let expected_routes: Vec<_> = expected
        .iter()
        .map(|(_, triage)| (Some((*triage).to_owned()), 1))
        .collect();
    assert_eq!(routed, expected_routes);
    json!({"notice":true,"system":ordinary_warning,"pickup":pickup,
           "roles":recipients.iter().map(|(_, role)| role).collect::<Vec<_>>()})
}

async fn warning_count(server: &Assembly, ticket: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND task_id=$2
         AND author_kind='system' AND audience='orchestrator'",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap()
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled terminal transition and restarted worker"
)]
async fn terminal_media_resumes_manifest_and_recipient_pages_with_frozen_links() {
    let mut server = Assembly::start().await;
    seed_project(&server).await;
    let mut named = Vec::new();
    for _ in 0..17 {
        named.push(queued_ticket(&server, "Terminal media page member").await);
    }
    named.sort();
    let trigger = named[0].clone();
    let round = linked_draft(&server, &trigger).await;
    let round_id = round["id"].as_str().unwrap();
    let empty_round = linked_draft(&server, &trigger).await;
    let late = queued_ticket(&server, "Linked only after completion").await;
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'legacy-done',1,'Legacy Done','done',10)",
    )
    .bind(PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET status_id=CASE WHEN id=$2 THEN 'legacy-done' ELSE 'done' END
         WHERE project_id=$1 AND id=ANY($3::text[])",
    )
    .bind(PROJECT)
    .bind(&trigger)
    .bind(&named)
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,task_id,details)
         SELECT 'terminal-item-'||lpad(n::text,2,'0'),$1,1,'media_item',$2,($3::text[])[(n-1)%17+1],
            jsonb_build_object('created_at',clock_timestamp())
         FROM generate_series(1,34) n",
    ).bind(PROJECT).bind(round_id).bind(&named).execute(&server.db.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
         VALUES('terminal-manifest',$1,1,'media_round_manifest',$2,
            jsonb_build_object('created_at',clock_timestamp(),'item_count',34,'page_count',2))",
    )
    .bind(PROJECT)
    .bind(round_id)
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
         SELECT 'terminal-manifest-page-'||ordinal,$1,1,'media_round_manifest_page',$2,
            jsonb_build_object('manifest_id','terminal-manifest','ordinal',ordinal,
                'items',jsonb_agg(jsonb_build_object(
                    'item_id','terminal-item-'||lpad(n::text,2,'0'),
                    'review_basis_signature','fixture') ORDER BY n))
         FROM (SELECT n,(n-1)/32 AS ordinal FROM generate_series(1,34) n) members
         GROUP BY ordinal",
    )
    .bind(PROJECT)
    .bind(round_id)
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.media_records SET state='open',details=details::jsonb ||
            jsonb_build_object('state','open','manifest_id','terminal-manifest')
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(round_id)
    .execute(&server.db.pool)
    .await
    .unwrap();

    // Hold the first insert of the second recipient page. The transition must
    // commit and the first page must remain visible while that transaction waits.
    sqlx::query(
        "CREATE FUNCTION checklist.fixture_terminal_pause() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN PERFORM pg_advisory_xact_lock(61421); RETURN NEW; END $$",
    )
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER fixture_terminal_pause BEFORE INSERT ON checklist.messages
         FOR EACH ROW WHEN (NEW.task_id='{}' AND NEW.author='system')
         EXECUTE FUNCTION checklist.fixture_terminal_pause()",
        named[8]
    )))
    .execute(&server.db.pool)
    .await
    .unwrap();
    let mut pause = server.db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(61421)")
        .execute(&mut *pause)
        .await
        .unwrap();

    let completed = owner(
        &server,
        "status_retire",
        json!({"status_id":"legacy-done","expected_revision":1,"remap_target_status_id":"done",
            "expected_task_revisions":{trigger.clone():1}}),
    )
    .await;
    assert_eq!(completed["retired"], true);
    let trigger_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.internal_receipts
         WHERE project_id=$1 AND subject_id=$2 AND family='media_terminal_trigger'",
    )
    .bind(PROJECT)
    .bind(&trigger)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(
        trigger_count, 1,
        "the ticket commits one durable terminal trigger"
    );
    let pool = server.db.pool.clone();
    let warnings = || async {
        sqlx::query_as::<_, (String, i64)>(
            "SELECT task_id::text,count(*) FROM checklist.messages
             WHERE project_id=$1 AND author='system' AND body LIKE '%has 34 undecided items%'
             GROUP BY task_id ORDER BY task_id",
        )
        .bind(PROJECT)
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    tokio::time::timeout(Duration::from_secs(25), async {
        while warnings().await.len() < 8 {
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
    })
    .await
    .expect("first recipient page commits after both manifest pages");
    assert_eq!(
        warnings().await,
        named[..8]
            .iter()
            .cloned()
            .map(|id| (id, 1))
            .collect::<Vec<_>>()
    );
    server.stop_http();
    pause.commit().await.unwrap();
    sqlx::query(
        "UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()-interval '1 second'
         WHERE project_id=$1 AND kind='media_terminal_warning' AND state='leased'",
    )
    .bind(PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.media_records SET task_id=$3
         WHERE project_id=$1 AND round_id=$2 AND task_id=$4",
    )
    .bind(PROJECT)
    .bind(round_id)
    .bind(&late)
    .bind(&named[16])
    .execute(&server.db.pool)
    .await
    .unwrap();

    server.restart_http_in_place().await;
    tokio::time::timeout(Duration::from_secs(25),async {
        loop {
            let pending: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.worker_jobs
                 WHERE project_id=$1 AND kind='media_terminal_warning' AND state IN ('ready','leased'))",
            ).bind(PROJECT).fetch_one(&server.db.pool).await.unwrap();
            if !pending { break; }
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
    }).await.expect("the restarted worker drains both linked rounds");
    assert_eq!(
        warnings().await,
        named.into_iter().map(|id| (id, 1)).collect::<Vec<_>>()
    );
    assert_eq!(round_state(&server, &empty_round).await, "archived");
}
