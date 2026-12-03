use super::*;

pub(crate) async fn projection_and_membership_batch() {
    let server = Server::start().await;
    let plan = server.plan("Original").await;
    let etag = check_projection(&server, &plan).await;
    let edited = edit_and_replay(&server, &plan, etag).await;
    check_membership_batch(&server, &edited).await;
}

pub(crate) async fn wrong_completion_cursor_keys() {
    let server = Server::start().await;
    let epic = server.epic("Epic").await;
    let member = server.task("Member", &epic).await;
    let foreign = server.task("Not a member", &epic).await;
    let plan = server.plan("Completion").await;
    let plan = data(server.change(&plan, &member, "add", None).await);
    reject_foreign_cursor_key(&server, &plan, &member, &foreign).await;
    assert_completion_state_unchanged(&server, &plan, &member, &foreign).await;
}

pub(crate) async fn membership_replacement() {
    let server = Server::start().await;
    let epic = server.epic("Epic").await;
    let first = server.task("First", &epic).await;
    let second = server.task("Second", &epic).await;
    let target = server.plan("Target").await;
    let source = server.plan("Source").await;
    let target = data(server.change(&target, &first, "add", None).await);
    let source = data(server.change(&source, &second, "add", None).await);
    replace_then_remove(&server, &target, &source, &first, &second).await;
}

pub(crate) async fn issuer_revocation() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let agent = server.enroll(&key, &machine, &binding, "revoked").await;
    let triage = server.start_triage(&agent, "Empty").await;
    revoke_component(&server, &agent.issuer_id).await;
    let fenced = server.list(&triage).await;
    assert_eq!(fenced["orchestration"]["state"], "fenced");
    assert_eq!(fenced["archived"], true);
    assert_eq!(
        fenced["revision"].as_i64().unwrap(),
        triage["revision"].as_i64().unwrap() + 1
    );
    assert_fence_events(&server, &fenced).await;
}

// Exercise the 3I call boundary inside real signed admission. The legacy 5A
// endpoint remains independent until 3I wires the callback into it.
async fn revoke_component(server: &Server, session: &str) {
    let method = "POST /v1/auth/issuers/{id}/revoke";
    let args = json!({"issuer_id":session});
    let signed = sign_command(&server.fixture, method, None, &args).await;
    let receipt = server.fixture.service.submit_owner(
        &server.fixture.owner.access_token, signed.command(method, None, &args), |db, proof| {
            let session = session.to_owned();
            Box::pin(async move {
                let fences = lock_session_work(db, &session, None).await?;
                sqlx::query("UPDATE checklist.issuer_bindings SET generation=generation+1,revoked_at=clock_timestamp()
                    WHERE id=$1 AND revoked_at IS NULL").bind(&session).execute(&mut *db).await?;
                sqlx::query("UPDATE checklist.sessions SET authorization_generation=authorization_generation+1,
                    revision=revision+1,state='fenced' WHERE id=$1").bind(&session).execute(&mut *db).await?;
                let events = reconcile_session_authority(db, &fences, WorkAttribution {
                    principal: proof.principal(), session: None, owner_proof: Some(proof.proof_id()),
                }, SessionAuthorityChange::IssuerRevoked).await?;
                let mut work = TransactionWork::new(json!({"issuer_id":session}));
                work.events = events;
                component_receipt(Ok(work))
            })
        },
    ).await.unwrap();
    assert_eq!(data(terminal_wire(receipt))["issuer_id"], session);
}

async fn assert_fence_events(server: &Server, triage: &Value) {
    let events: Vec<(String, i64, bool)> = sqlx::query_as(
        "SELECT kind,entity_revision::bigint,owner_proof_id IS NOT NULL FROM checklist.events
         WHERE project_id=$1 AND entity_id=$2
           AND kind IN ('triage_orchestration_fenced','triage_archived_automatically')
         ORDER BY kind",
    )
    .bind(&server.project)
    .bind(id(triage))
    .fetch_all(&server.fixture.pool)
    .await
    .unwrap();
    let revision = triage["revision"].as_i64().unwrap();
    assert_eq!(
        events,
        vec![
            ("triage_archived_automatically".into(), revision, true),
            ("triage_orchestration_fenced".into(), revision, true),
        ]
    );
}

pub(crate) async fn last_member_exit_and_revocation() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let agent = server.enroll(&key, &machine, &binding, "exit-race").await;
    let triage = server.start_triage(&agent, "Last member").await;
    let epic = server.epic("Epic").await;
    let ticket = server.task("Member", &epic).await;
    let triage = data(server.change(&triage, &ticket, "add", Some(&agent)).await);
    race_member_exit_and_revocation(&server, &ticket, &agent).await;
    assert_terminal_member_revoked(&server, &ticket, &triage).await;
}

pub(crate) async fn reenrollment_authority() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let agent = server.enroll(&key, &machine, &binding, "reenrolled").await;
    let triage = server.start_triage(&agent, "Empty").await;
    let session = &agent.issuer_id;
    let initial_generation: i64 = agent.issuer_generation.parse().unwrap();
    for (prior_generation, preserve_binding) in
        [(initial_generation, true), (initial_generation + 1, false)]
    {
        reconcile_reenrollment(&server, session, prior_generation, preserve_binding).await;
        let observed = server.list(&triage).await;
        assert_eq!(observed["archived"], !preserve_binding);
        assert_eq!(
            observed["orchestration"]["id"],
            triage["orchestration"]["id"]
        );
        if preserve_binding {
            assert_eq!(observed["orchestration_connection"], "recovery_required");
        } else {
            assert_eq!(observed["orchestration"]["state"], "fenced");
        }
    }
}

pub(crate) async fn plan_restart() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let agent = server.enroll(&key, &machine, &binding, "restarted").await;
    let triage = server.start_triage(&agent, "Restarted").await;
    let epic = server.epic("Epic").await;
    let ticket = server.task("Member", &epic).await;
    let triage = data(server.change(&triage, &ticket, "add", Some(&agent)).await);
    let plan = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&triage, "finish"),
                Some(&agent),
            )
            .await,
    );
    let restarted = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&plan, "start"),
                Some(&agent),
            )
            .await,
    );
    assert_ne!(
        restarted["orchestration"]["id"],
        plan["orchestration"]["id"]
    );
    assert_eq!(
        restarted["orchestration"]["previous_orchestration_id"],
        plan["orchestration"]["id"]
    );
}

pub(crate) async fn exit_timestamp() {
    let server = Server::start().await;
    let epic = server.epic("Epic").await;
    let ticket = server.task("Member", &epic).await;
    let plan = server.plan("Plan").await;
    let plan = data(server.change(&plan, &ticket, "add", None).await);
    let departed = data(server.change(&plan, &ticket, "remove", None).await);
    let (stored, timestamp): (Value, Value) = sqlx::query_as(
        "SELECT details->'exit',to_jsonb(exited_at) FROM checklist.triage_memberships
         WHERE project_id=$1 AND task_id=$2",
    )
    .bind(&server.project)
    .bind(id(&ticket))
    .fetch_one(&server.fixture.pool)
    .await
    .unwrap();
    assert!(stored.get("exited_at").is_none());
    assert_eq!(
        departed["membership_history"][0]["exit"]["exited_at"],
        timestamp
    );
}

async fn check_projection(server: &Server, plan: &Value) -> String {
    let mut db = server.fixture.pool.acquire().await.unwrap();
    let binding = server.binding(&server.fixture.owner);
    let selector = json!({"triage_id":id(plan)});
    let read = triages::list(&mut db, &server.project, &selector, &binding)
        .await
        .unwrap();
    let projected = triages::list(
        &mut db,
        &server.project,
        &json!({"triage_id":id(plan),"fields":["name"]}),
        &binding,
    )
    .await
    .unwrap();
    assert_eq!(
        projected.data["groups"][0],
        json!({
            "id":id(plan),"name":plan["name"],"key":plan["key"],"revision":plan["revision"]
        })
    );
    assert!(matches!(
        triages::list(
            &mut db,
            crate::identity_fixture::OTHER_PROJECT,
            &selector,
            &binding
        )
        .await,
        Err(ReadError::Rule("NOT_FOUND", _))
    ));
    drop(db);

    read.etag
}

async fn edit_and_replay(server: &Server, plan: &Value, etag: String) -> Value {
    let mut intent = json!({"triage_id":id(plan),"expected_revision":plan["revision"],"name":"Edited","if_match":etag});
    let signed = sign_command(
        &server.fixture,
        "triage_edit",
        Some(&server.project),
        &intent,
    )
    .await;
    let receipt = server.signed_triage("triage_edit", &intent, &signed).await;
    let edited = data(receipt.clone());
    assert_eq!(edited["name"], "Edited");
    assert_eq!(
        server.signed_triage("triage_edit", &intent, &signed).await,
        receipt
    );

    intent["name"] = json!("Stale");
    assert_eq!(
        code(&server.response("triage_edit", intent, None).await),
        "REVISION_CONFLICT"
    );

    edited
}

async fn check_membership_batch(server: &Server, edited: &Value) {
    let epic = server.epic("Stable Epic").await;
    let one = server.task("First member", &epic).await;
    let two = server.task("Second member", &epic).await;
    let changes = json!({"triage_id":id(edited),"expected_revision":edited["revision"],
    "changes":[
        {"task_id":id(&one),"expected_task_revision":one["revision"],"action":"add"},
        {"task_id":id(&two),"expected_task_revision":999,"action":"add"}
    ]});
    let refused = server
        .response("group_membership", changes.clone(), None)
        .await;
    assert_eq!(code(&refused), "REVISION_CONFLICT");
    assert_eq!(server.list(edited).await["revision"], edited["revision"]);
    assert_eq!(server.list(edited).await["membership_history"], json!([]));
    add_valid_members(server, changes, &epic, [&one, &two]).await;
}

async fn reject_foreign_cursor_key(server: &Server, plan: &Value, member: &Value, foreign: &Value) {
    let mut args = transition_args(plan, &[member], "complete");
    args["expected_direction_cursors"] = json!({id(foreign):"cursor"});
    let signed = sign_command(
        &server.fixture,
        "triage_transition",
        Some(&server.project),
        &args,
    )
    .await;
    let receipt = server
        .signed_triage("triage_transition", &args, &signed)
        .await;
    assert_eq!(code(&receipt), "DIRECTION_CURSOR_REQUIRED");
    assert_eq!(receipt["command_id"], signed.mutation().command_id);
    assert_eq!(
        server
            .signed_triage("triage_transition", &args, &signed)
            .await,
        receipt
    );
}

async fn replace_then_remove(
    server: &Server,
    target: &Value,
    source: &Value,
    first: &Value,
    second: &Value,
) {
    let replaced = server.owner("group_membership", json!({
        "triage_id":id(target),"expected_revision":target["revision"],"changes":[
            {"task_id":id(first),"expected_task_revision":first["revision"],"action":"remove"},
            {"task_id":id(second),"expected_task_revision":second["revision"],"action":"add"},
        ],
    })).await;
    assert_eq!(replaced["archived"], false);
    assert_eq!(replaced["task_ids"], json!([id(second)]));
    assert_eq!(server.list(source).await["archived"], true);
    let emptied = server.owner("group_membership", json!({
        "triage_id":id(&replaced),"expected_revision":replaced["revision"],"changes":[
            {"task_id":id(second),"expected_task_revision":second["revision"],"action":"remove"},
        ],
    })).await;
    assert_eq!(emptied["task_ids"], json!([]));
    assert_eq!(emptied["archived"], true);
}

async fn race_member_exit_and_revocation(server: &Server, ticket: &Value, agent: &Credentials) {
    let mut blocker = server.fixture.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut blocker, &server.project)
        .await
        .unwrap();
    let second = tokio::sync::Notify::new();
    let terminal = server.work(ticket, WorkEvent::Status, None, Some("canceled"));
    let revocation = async {
        second.notified().await;
        revoke_component(server, &agent.issuer_id).await;
    };
    let release = async {
        wait_for_project_waiters(server, 1).await;
        second.notify_one();
        wait_for_project_waiters(server, 2).await;
        blocker.commit().await.unwrap();
    };
    tokio::join!(terminal, revocation, release);
}

async fn reconcile_reenrollment(
    server: &Server,
    session: &str,
    prior_generation: i64,
    preserve_binding: bool,
) {
    let mut db = server.fixture.pool.begin().await.unwrap();
    let fences = lock_session_work(&mut db, session, Some(&server.project))
        .await
        .unwrap();
    let new_generation = prior_generation + 1;
    sqlx::query("UPDATE checklist.sessions SET authorization_generation=$2 WHERE id=$1")
        .bind(session)
        .bind(new_generation)
        .execute(&mut *db)
        .await
        .unwrap();
    let events = reconcile_session_authority(
        &mut db,
        &fences,
        WorkAttribution {
            principal: session,
            session: Some((session, new_generation)),
            owner_proof: None,
        },
        SessionAuthorityChange::Reenrolled {
            prior_generation,
            new_generation,
            preserve_binding,
        },
    )
    .await
    .unwrap();
    let kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
    if preserve_binding {
        assert_eq!(kinds, ["triage_orchestration_recovery_required"]);
    } else {
        assert_eq!(
            kinds,
            [
                "triage_orchestration_fenced",
                "triage_archived_automatically"
            ]
        );
    }
    db.commit().await.unwrap();
}

async fn assert_completion_state_unchanged(
    server: &Server,
    plan: &Value,
    member: &Value,
    foreign: &Value,
) {
    assert_eq!(server.list(plan).await, *plan);
    assert_eq!(
        server.task_now(member).await["revision"],
        member["revision"]
    );
    assert_eq!(
        server.task_now(member).await["status_id"],
        member["status_id"]
    );
    assert_eq!(
        server.task_now(foreign).await["revision"],
        foreign["revision"]
    );
}

async fn assert_terminal_member_revoked(server: &Server, ticket: &Value, triage: &Value) {
    assert_eq!(server.task_now(ticket).await["status_category"], "canceled");
    let fenced = server.list(triage).await;
    assert_eq!(fenced["task_ids"], json!([]));
    assert_eq!(fenced["archived"], true);
    assert_eq!(fenced["orchestration"]["state"], "fenced");
    assert_eq!(
        fenced["membership_history"][0]["exit"]["reason"],
        "canceled"
    );
    assert_fence_events(server, &fenced).await;
}

async fn add_valid_members(
    server: &Server,
    mut changes: Value,
    epic: &Value,
    [one, two]: [&Value; 2],
) {
    changes["changes"][1]["expected_task_revision"] = two["revision"].clone();
    let members = server.owner("group_membership", changes).await;
    assert_eq!(members["task_ids"], json!([id(one), id(two)]));
    assert_eq!(server.task_now(one).await["epic_id"], id(epic));
    assert_eq!(server.task_now(two).await["epic_id"], id(epic));
}
