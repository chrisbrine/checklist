use super::*;
use checklist_domain::identity::Digest;

pub(crate) async fn native_scope() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let enrolled = server.enroll(&key, &machine, &binding, "exact-lead").await;
    let plan = server.plan("Verified native coordinator").await;
    assert_foreign_plan_refused(&server, &enrolled).await;
    let group = data(orchestrate(&server, &enrolled, &plan, "start").await);
    let checkpoint = data(orchestrate(&server, &enrolled, &group, "checkpoint").await);
    assert_eq!(
        checkpoint["orchestration"]["id"],
        group["orchestration"]["id"]
    );
    assert!(
        checkpoint["orchestration"]
            .get("execution_domain_digest")
            .is_none()
    );
    let after = assert_checkpoint_fences(&server, &enrolled, &group, &checkpoint).await;
    assert_missing_native_registration_refused(&server, &enrolled, &after).await;
}

async fn assert_checkpoint_fences(
    server: &Server,
    enrolled: &Credentials,
    group: &Value,
    checkpoint: &Value,
) -> Value {
    change_coordinator_policy(server, &json!(["claude"])).await;
    assert_eq!(
        code(&orchestrate(server, enrolled, checkpoint, "checkpoint").await),
        "POLICY_DENIED"
    );
    change_coordinator_policy(server, &json!(["codex", "claude"])).await;
    sqlx::query(
        "UPDATE checklist.triage_orchestrations
         SET details=details || '{\"execution_domain_digest\":\"other-domain\"}'::jsonb
         WHERE project_id=$1 AND triage_id=$2 AND ended_at IS NULL",
    )
    .bind(&server.project)
    .bind(id(group))
    .execute(&server.fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        code(&orchestrate(server, enrolled, checkpoint, "checkpoint").await),
        "FORBIDDEN"
    );
    let after = server.list(group).await;
    assert_eq!(after["revision"], checkpoint["revision"]);
    assert_eq!(
        after["orchestration"]["revision"],
        checkpoint["orchestration"]["revision"]
    );
    after
}

async fn assert_missing_native_registration_refused(
    server: &Server,
    enrolled: &Credentials,
    triage: &Value,
) {
    sqlx::query("DELETE FROM checklist.native_conversations WHERE session_id=$1")
        .bind(&enrolled.issuer_id)
        .execute(&server.fixture.pool)
        .await
        .unwrap();
    assert_eq!(
        code(&orchestrate(server, enrolled, triage, "checkpoint").await),
        "ACTUAL_SESSION_REQUIRED"
    );
    assert_eq!(server.list(triage).await["revision"], triage["revision"]);
}

async fn assert_foreign_plan_refused(server: &Server, enrolled: &Credentials) {
    let foreign = crate::identity_fixture::OTHER_PROJECT;
    sqlx::query(
        "INSERT INTO checklist.triages (project_id,id,key,revision,name)
        VALUES ($1,'foreign-triage','OTHER-T99',1,'Foreign plan')",
    )
    .bind(foreign)
    .execute(&server.fixture.pool)
    .await
    .unwrap();
    let result = orchestrate(
        server,
        enrolled,
        &json!({"id":"foreign-triage","revision":1}),
        "start",
    )
    .await;
    assert_eq!(code(&result), "NOT_FOUND");
}

async fn change_coordinator_policy(server: &Server, allowed: &Value) {
    let policy = json!({
        "allowed_providers":allowed,"roles":{"coordinator":{"providers":["codex"]}}
    });
    sqlx::query(
        "UPDATE checklist.projects SET details=details || jsonb_build_object('policy',$2::jsonb),
        policy_revision=policy_revision+1 WHERE id=$1",
    )
    .bind(&server.project)
    .bind(&policy)
    .execute(&server.fixture.pool)
    .await
    .unwrap();
}

async fn orchestrate(
    server: &Server,
    enrolled: &Credentials,
    triage: &Value,
    action: &str,
) -> Value {
    server
        .response(
            "triage_orchestrate",
            json!({"triage_id":triage["id"],
        "expected_revision":triage["revision"],"action":action}),
            Some(enrolled),
        )
        .await
}

pub(crate) async fn atomic_direction() {
    let server = Server::start().await;
    let (group, tasks) = prepare_direction_members(&server).await;
    let [clear, directed] = [&tasks[0], &tasks[1]];
    let [clear_cursor, directed_cursor] = [
        cursor(&server, clear).await,
        cursor(&server, directed).await,
    ];
    let stale = finish(&server, &group, &tasks, [&clear_cursor, &clear_cursor]).await;
    assert_blocker(&stale, directed, "CURSOR_RESET");
    let direction = assert_pending_direction_keeps_members(
        &server,
        &group,
        &tasks,
        [&clear_cursor, &directed_cursor],
    )
    .await;
    assert_completion_after_waiver(&server, &group, &tasks, &clear_cursor, &direction).await;
}

async fn prepare_direction_members(server: &Server) -> (Value, [Value; 2]) {
    let epic = server.epic("Direction fixtures").await;
    let mut tasks = [
        server.task("Clear member", &epic).await,
        server.task("Directed member", &epic).await,
    ];
    let mut group = server.plan("Check every direction").await;
    for task in &mut tasks {
        group = data(server.change(&group, task, "add", None).await);
        prepare_completion(server, id(task)).await;
        *task = server.task_now(task).await;
    }
    (group, tasks)
}

async fn assert_completion_after_waiver(
    server: &Server,
    group: &Value,
    tasks: &[Value; 2],
    clear_cursor: &str,
    direction: &Value,
) {
    let [clear, directed] = tasks;
    data(
        communicate(
            server,
            "direction_waive",
            json!({"message_id":direction["id"],
        "expected_revision":direction["revision"],"reason":"The fixture's direction is satisfied"}),
        )
        .await,
    );
    let fresh = cursor(server, directed).await;
    let completed = data(finish(server, group, tasks, [clear_cursor, &fresh]).await);
    assert_eq!(
        completed["completed_task_ids"],
        json!([clear["id"], directed["id"]])
    );
    assert_eq!(completed["triage"]["member_count"], 0);
}

async fn assert_pending_direction_keeps_members(
    server: &Server,
    group: &Value,
    tasks: &[Value; 2],
    cursors: [&str; 2],
) -> Value {
    let [clear, directed] = tasks;
    let direction = data(
        communicate(
            server,
            "message_send",
            json!({
                "task_id":directed["id"],"body":"Owner instruction for this member",
                "requires_action":true
            }),
        )
        .await,
    );
    let pending = finish(server, group, tasks, cursors).await;
    assert_blocker(&pending, directed, "USER_DIRECTION_PENDING");
    assert_eq!(
        server.list(group).await["task_ids"],
        json!([clear["id"], directed["id"]])
    );
    direction
}

fn assert_blocker(receipt: &Value, task: &Value, expected: &str) {
    assert_eq!(code(receipt), "TRIAGE_TRANSITION_BLOCKED", "{receipt}");
    let blockers = receipt["error"]["details"]["blockers"].as_array().unwrap();
    assert_eq!(blockers.len(), 1, "{receipt}");
    assert_eq!(blockers[0]["task_id"], task["id"]);
    assert_eq!(blockers[0]["code"], expected);
}

async fn cursor(server: &Server, task: &Value) -> String {
    let data = server
        .fixture
        .service
        .workflow_read(
            &server.fixture.owner.access_token,
            Some(&server.project),
            "task_context",
            &json!({"task_id":task["id"]}),
        )
        .await
        .unwrap();
    data["direction_cursor"].as_str().unwrap().to_owned()
}

async fn finish(server: &Server, group: &Value, tasks: &[Value; 2], cursors: [&str; 2]) -> Value {
    let [a, b] = [
        server.task_now(&tasks[0]).await,
        server.task_now(&tasks[1]).await,
    ];
    let args = json!({"triage_id":group["id"],"expected_revision":group["revision"],"action":"complete",
        "expected_member_revisions":{(id(&a)):a["revision"],(id(&b)):b["revision"]},
        "expected_direction_cursors":{(id(&a)):cursors[0],(id(&b)):cursors[1]}});
    let method = "triage_transition";
    let signed = sign_command(&server.fixture, method, Some(&server.project), &args).await;
    terminal_wire(
        server
            .fixture
            .service
            .write_workflow(
                &server.fixture.owner.access_token,
                &server.project,
                method,
                &args,
                (signed.mutation(), None),
            )
            .await
            .unwrap(),
    )
}

async fn communicate(server: &Server, method: &str, args: Value) -> Value {
    let signed = sign_command(&server.fixture, method, Some(&server.project), &args).await;
    terminal_wire(
        server
            .fixture
            .service
            .submit_owner_communication(
                &server.fixture.owner.access_token,
                signed.command(method, Some(&server.project), &args),
                server.fixture.store.clone(),
                None,
            )
            .await
            .unwrap(),
    )
}

async fn prepare_completion(server: &Server, task: &str) {
    let mut db = server.fixture.pool.begin().await.unwrap();
    let decision = "Synthetic reviewed evidence";
    let evidence = json!({"kind":"decision","decision":{"text":decision,"sha256":Digest::hash(decision.as_bytes())},
        "artifact_refs":[],"acceptance_evidence":[]});
    let digest = Digest::canonical(&evidence).unwrap();
    let manifest = format!("decision-{task}");
    sqlx::query("INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
        VALUES ($1,$2,1,$3,$4,1,now(),$5)")
        .bind(&server.project).bind(&manifest).bind(task).bind(digest.as_bytes())
        .bind(json!({"evidence":evidence,"required_gates":[]})).execute(&mut *db).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET readiness='ready',current_manifest_id=$3 WHERE project_id=$1 AND id=$2")
        .bind(&server.project).bind(task).bind(manifest).execute(&mut *db).await.unwrap();
    db.commit().await.unwrap();
}
