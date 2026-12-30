use super::*;

#[checklist_test_pg::pg_test]
async fn health_reply_outcome_reaches_the_current_orchestrator_once() {
    check_outcome_delivery(Orchestrator::Other).await;
}

#[checklist_test_pg::pg_test]
async fn health_reply_to_a_triage_plan_stays_in_history() {
    check_outcome_delivery(Orchestrator::None).await;
}

#[checklist_test_pg::pg_test]
async fn health_reply_outcome_does_not_echo_to_the_replying_orchestrator() {
    check_outcome_delivery(Orchestrator::Holder).await;
}

#[checklist_test_pg::pg_test]
async fn outcome_with_zero_recipients_has_a_history_only_receipt() {
    let case = Case::new().await;
    let (holder, _) = enroll_workers(&case).await;
    let mut tx = case.db.pool.begin().await.unwrap();
    let result = checklist_store_communication::messages::health_outcome::append(
        &mut tx,
        PROJECT,
        TICKET,
        "Health outcome",
        &holder.issuer_id,
    )
    .await
    .unwrap()
    .outcome;
    assert_eq!(
        (
            &result["delivery_status"],
            &result["deliveries"],
            &result["pickup_pending"]
        ),
        (&json!("history_only"), &json!([]), &Value::Null),
    );
    tx.commit().await.unwrap();
}

enum Orchestrator {
    Other,
    Holder,
    None,
}

async fn check_outcome_delivery(orchestrator: Orchestrator) {
    let case = Case::new().await;
    let (holder, other) = enroll_workers(&case).await;
    let start = OffsetDateTime::now_utc() - Duration::hours(1);
    let facts = configure(&case, &holder, start).await;
    let (session, expected_deliveries) = match orchestrator {
        Orchestrator::Other => (Some(other.issuer_id.as_str()), 1),
        Orchestrator::Holder => (Some(holder.issuer_id.as_str()), 0),
        Orchestrator::None => (None, 0),
    };
    seed_triage(&case.db.pool).await;
    if let Some(session) = session {
        seed_orchestration(&case.db.pool, session).await;
    }
    let request = respond_to_health_request(&case, &holder, &facts, start).await;
    let message = outcome_note(&case.db.pool, &request).await;
    assert_delivery(&case, &holder, &other, &message, expected_deliveries).await;
}

async fn enroll_workers(case: &Case) -> (Credentials, Credentials) {
    let (key, machine, mut binding) = case.agent_machine().await;
    let holder = case.db.agent(&key, &machine, &binding).await;
    binding.conversation = "health-orchestrator".into();
    let other = case.db.agent(&key, &machine, &binding).await;
    (holder, other)
}

async fn assert_delivery(
    case: &Case,
    holder: &Credentials,
    other: &Credentials,
    message: &str,
    expected_deliveries: usize,
) {
    assert_eq!(inbox_outcome_count(case, holder, message).await, 0);
    assert_eq!(
        inbox_outcome_count(case, other, message).await,
        expected_deliveries
    );
}

async fn respond_to_health_request(
    case: &Case,
    holder: &Credentials,
    facts: &Facts,
    start: OffsetDateTime,
) -> String {
    case.db
        .store
        .observe_activity_health(facts, PROJECT, TICKET, start + Duration::minutes(15))
        .await
        .unwrap();
    let pending = health_get(&case.db.store, &case.owner(), facts, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    let request = pending["request_id"].as_str().unwrap();
    let args = json!({"request_id":request,"expected_revision":pending["revision"],"progress":"Still working"});
    let response = answer(case, holder, facts, &args).await;
    assert_eq!(response["outcome"], "resumed");
    assert_health_replay(case, holder, facts, request).await;
    request.to_owned()
}

async fn assert_health_replay(case: &Case, holder: &Credentials, facts: &Facts, request: &str) {
    let current = health_get(&case.db.store, &case.owner(), facts, PROJECT, TICKET)
        .await
        .unwrap()
        .data;
    let args = json!({"request_id":request,"expected_revision":current["revision"],"progress":"Still working"});
    let replay = answer(case, holder, facts, &args).await;
    assert_eq!(replay["replayed"], true);
}

async fn seed_triage(pool: &PgPool) {
    let statements = [
        "INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES($1,'health-triage','ID-T1',1,'Health Triage')",
        "INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
         VALUES($1,'health-membership',1,'health-triage',$2,clock_timestamp())",
    ];
    sqlx::query(statements[0])
        .bind(PROJECT)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(statements[1])
        .bind(PROJECT)
        .bind(TICKET)
        .execute(pool)
        .await
        .unwrap();
}

async fn seed_orchestration(pool: &PgPool, session: &str) {
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations
           (project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at)
         VALUES($1,'health-orchestration',1,'health-triage',$2,1,'active',clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(session)
    .execute(pool)
    .await
    .unwrap();
}

async fn outcome_note(pool: &PgPool, request: &str) -> String {
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT id::text,pickup_pending FROM checklist.messages
         WHERE project_id=$1 AND task_id=$2 AND author_kind='system' AND body=$3",
    )
    .bind(PROJECT)
    .bind(TICKET)
    .bind(format!(
        "Work health check {request} ended with outcome resumed."
    ))
    .fetch_all(pool)
    .await
    .unwrap();
    let [(id, false)] = rows.as_slice() else {
        panic!("expected one outcome note without pending pickup, found {rows:?}");
    };
    id.clone()
}

async fn read_inbox(case: &Case, agent: &Credentials) -> Value {
    let subject = case
        .db
        .service
        .authenticate(&agent.access_token, Audience::Agent)
        .await
        .unwrap();
    let mut db = case.db.pool.acquire().await.unwrap();
    let inbox = communication::inbox(
        &mut db,
        &subject,
        Some(PROJECT),
        &[PROJECT.into()],
        false,
        vec![],
    )
    .await
    .unwrap();
    serde_json::from_str(inbox.get()).unwrap()
}

async fn inbox_outcome_count(case: &Case, agent: &Credentials, message: &str) -> usize {
    let inbox = read_inbox(case, agent).await;
    inbox["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|delivery| delivery["message_id"] == message)
        .inspect(|delivery| {
            assert_eq!(delivery["recipient_role"], "triage_orchestrator");
            assert_eq!(delivery["state"], "queued");
        })
        .count()
}
