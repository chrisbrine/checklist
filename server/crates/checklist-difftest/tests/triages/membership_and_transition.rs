use super::*;

pub(crate) async fn membership() -> Value {
    let server = Server::start().await;
    let epic = server.epic("Stable Epic").await;
    let other_epic = server.epic("Other Epic").await;
    let x = server.task("Implementation", &epic).await;
    let y = server.task("Unattached control", &other_epic).await;
    let plan = server.plan("Plan").await;
    let (a, b, helper) = membership_agents(&server).await;
    let i = server.start_triage(&a, "Implement").await;
    let r = server.start_triage(&b, "Review").await;
    let (plan_after_helper, foreign_add, helper_retained) =
        claim_in_plan_and_active_triage(&server, &plan, [&x, &y], &i, [&a, &helper]).await;
    let (return_recorded, review_moved, review_carried, returned) =
        review_and_return(&server, &x, [&i, &r], [&helper, &b]).await;
    let (done, removed, active_count) = finish_and_remove(&server, [&x, &y], &i, &a).await;
    json!({
        "plan_claim_exit":plan_after_helper["membership_history"][0]["exit"]["reason"],
        "empty_plan_archived":plan_after_helper["archived"], "foreign_add":foreign_add,
        "helper_retained":helper_retained,"return_recorded":return_recorded,"review_moved":review_moved,
        "review_carried":review_carried,"returned":returned,"done_exit":done["membership_history"][1]["exit"]["reason"],
        "done_members":done["member_count"],"removed_exit":removed["membership_history"][2]["exit"]["reason"],
        "open_intervals":active_count,"stable_epics":server.task_now(&x).await["epic_id"]==id(&epic) &&
            server.task_now(&y).await["epic_id"]==id(&other_epic)
    })
}

pub(crate) async fn orchestration() -> Value {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let a = server.enroll(&key, &machine, &binding, "original").await;
    let b = server.enroll(&key, &machine, &binding, "successor").await;
    let group = server.start_triage(&a, "Owned").await;
    let duplicate = code(
        &server
            .response("triage_orchestrate", json!({"action":"start"}), Some(&a))
            .await,
    );
    let e = server.epic("Stable Epic").await;
    let x = server.task("Member", &e).await;
    let group = data(server.change(&group, &x, "add", Some(&a)).await);
    let new = server.enroll(&key, &machine, &binding, "original").await;
    let (group, fenced, rejected_checkpoint, duplicate_rebind, rebound) =
        resume_orchestration(&server, &group, &a, &new).await;
    let (takeover, old_checkpoint, finished, archived) =
        take_over_and_finish(&server, &group, &b, &new).await;
    json!({"duplicate":duplicate,"verified_rebind":rebound,"duplicate_after_rebind":duplicate_rebind,"fenced_before_resume":fenced,
        "checkpoint_before_resume":rejected_checkpoint,"takeover":takeover,"former_checkpoint":old_checkpoint,"finish_plan":finished["plan"],
        "finish_archived":finished["archived"],"finish_members":finished["member_count"],
        "empty_finish_archived":archived["archived"],"stable_epic":server.task_now(&x).await["epic_id"]==id(&e)})
}

pub(crate) async fn transition() -> Value {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let a = server.enroll(&key, &machine, &binding, "transition").await;
    let (plan, destination, e, x, y) = transition_plans(&server).await;
    let (refused, no_partial, ok) = refuse_then_defer(&server, &plan, [&x, &y], &a).await;
    let plan = &ok["triage"];
    let current_x = server.task_now(&x).await;
    let current_y = server.task_now(&y).await;
    let (same, no_op_unchanged, subset, no_direction) =
        check_transition_refusals(&server, plan, [&current_x, &current_y], &x, &a).await;
    let raced = race_move_and_cancel(
        &server,
        plan,
        &destination,
        &x,
        [&current_x, &current_y],
        &a,
    )
    .await;
    let (no_partial_race, canceled) = verify_race_and_cancel(
        &server,
        plan,
        &destination,
        [&x, &y],
        [&current_x, &current_y],
        &a,
    )
    .await;
    json!({"blocked":code(&refused),"blocker":refused["error"]["details"]["blockers"][0]["code"],
        "no_partial":no_partial,"transition_status":plan["status_category"],"transition_count":plan["member_count"],
        "changed":ok["changed_task_ids"].as_array().unwrap().len(),"same_status_no_op":same["no_op"],
        "same_status_unchanged":no_op_unchanged,"no_direction_cursor":no_direction,"raced":raced,
        "subset_revision":subset,
        "no_partial_race":no_partial_race,"cancel_exit":canceled["triage"]["membership_history"][1]["exit"]["reason"],
        "cancel_archived":canceled["triage"]["archived"],"stable_epics":server.task_now(&x).await["epic_id"]==id(&e)
            && server.task_now(&y).await["epic_id"]==id(&e)})
}

async fn membership_agents(server: &Server) -> (Credentials, Credentials, Credentials) {
    let (key, machine, binding) = server.machine().await;
    let a = server
        .enroll(&key, &machine, &binding, "implementation")
        .await;
    let b = server.enroll(&key, &machine, &binding, "review").await;
    let helper = server.enroll(&key, &machine, &binding, "helper").await;
    (a, b, helper)
}

async fn claim_in_plan_and_active_triage(
    server: &Server,
    plan: &Value,
    [x, y]: [&Value; 2],
    i: &Value,
    [a, helper]: [&Credentials; 2],
) -> (Value, Value, bool) {
    data(server.change(plan, x, "add", None).await);
    server
        .work(x, WorkEvent::Claim { review: false }, Some(helper), None)
        .await;
    let plan_after_helper = server.list(plan).await;
    data(server.change(i, x, "add", Some(a)).await);
    let foreign_add = code(&server.change(i, y, "add", Some(helper)).await);
    server
        .work(
            x,
            WorkEvent::Claim { review: false },
            Some(helper),
            Some("active"),
        )
        .await;
    let helper_retained = server.list(i).await["task_ids"] == json!([id(x)]);
    (plan_after_helper, foreign_add, helper_retained)
}

async fn review_and_return(
    server: &Server,
    x: &Value,
    [i, r]: [&Value; 2],
    [helper, b]: [&Credentials; 2],
) -> (bool, bool, bool, bool) {
    let pin = server
        .work(x, WorkEvent::Submission, Some(helper), Some("review"))
        .await;
    let return_recorded = pin.as_deref() == Some(id(i))
        && server.list(i).await["members"][0]["return_triage_id"] == id(i);
    server
        .work(x, WorkEvent::Claim { review: true }, Some(b), None)
        .await;
    let review_moved = server.list(i).await["member_count"] == 0
        && server.list(r).await["task_ids"] == json!([id(x)]);
    let review_carried = server.list(r).await["members"][0]["return_triage_id"] == id(i);
    server
        .work(
            x,
            WorkEvent::VerdictReturn {
                return_triage: pin.as_deref(),
            },
            Some(b),
            Some("queued"),
        )
        .await;
    let returned = server.list(i).await["task_ids"] == json!([id(x)])
        && server.list(r).await["member_count"] == 0;
    (return_recorded, review_moved, review_carried, returned)
}

async fn finish_and_remove(
    server: &Server,
    [x, y]: [&Value; 2],
    i: &Value,
    a: &Credentials,
) -> (Value, Value, i64) {
    server.work(x, WorkEvent::Status, None, Some("done")).await;
    let done = server.list(i).await;
    let removed = data(server.change(i, y, "add", Some(a)).await);
    let removed = data(
        server
            .response("group_membership", member_args(&removed, y, "remove"), None)
            .await,
    );
    let active_count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.triage_memberships WHERE project_id=$1 AND exited_at IS NULL")
        .bind(&server.project).fetch_one(&server.fixture.pool).await.unwrap();
    (done, removed, active_count)
}

async fn resume_orchestration(
    server: &Server,
    group: &Value,
    a: &Credentials,
    new: &Credentials,
) -> (Value, bool, Value, Value, bool) {
    let after = server.list(group).await;
    let fenced = after["orchestration_connection"] == "recovery_required";
    let refusal = server
        .response(
            "triage_orchestrate",
            orchestration_args(&after, "checkpoint"),
            Some(new),
        )
        .await;
    let rejected_checkpoint = code(&refusal);
    assert_eq!(
        refusal["error"]["details"]["resume_command"]["arguments"]["expected_revision"],
        after["revision"]
    );
    let duplicate_rebind = code(
        &server
            .response("triage_orchestrate", json!({"action":"start"}), Some(new))
            .await,
    );
    let group = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&after, "resume"),
                Some(new),
            )
            .await,
    );
    let rebound = a.issuer_id == new.issuer_id
        && group["orchestrator"]["session_id"] == a.issuer_id
        && group["orchestration_connection"] == "current"
        && group["orchestration"]["resumed_from_orchestration_id"] == after["orchestration"]["id"]
        && group["orchestration"]["id"] != after["orchestration"]["id"];
    (
        group,
        fenced,
        rejected_checkpoint,
        duplicate_rebind,
        rebound,
    )
}

async fn take_over_and_finish(
    server: &Server,
    group: &Value,
    b: &Credentials,
    new: &Credentials,
) -> (bool, Value, Value, Value) {
    let old = group["orchestration"]["id"].clone();
    let taken = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(group, "takeover"),
                Some(b),
            )
            .await,
    );
    let takeover = taken["orchestrator"]["session_id"] == b.issuer_id
        && taken["orchestration"]["takeover_from_orchestration_id"] == old;
    let old_checkpoint = code(
        &server
            .response(
                "triage_orchestrate",
                orchestration_args(&taken, "checkpoint"),
                Some(new),
            )
            .await,
    );
    let current = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&taken, "checkpoint"),
                Some(b),
            )
            .await,
    );
    let finished = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&current, "finish"),
                Some(b),
            )
            .await,
    );
    let empty = server.start_triage(b, "Empty").await;
    let archived = data(
        server
            .response(
                "triage_orchestrate",
                orchestration_args(&empty, "finish"),
                None,
            )
            .await,
    );
    (takeover, old_checkpoint, finished, archived)
}

async fn refuse_then_defer(
    server: &Server,
    plan: &Value,
    [x, y]: [&Value; 2],
    a: &Credentials,
) -> (Value, bool, Value) {
    // A work marker blocks ordinary transitions without minting a claim.
    sqlx::query("UPDATE checklist.tickets SET details=details || '{\"active_verification_request_id\":\"fixture\"}'
        WHERE project_id=$1 AND id=$2").bind(&server.project).bind(id(y)).execute(&server.fixture.pool).await.unwrap();
    let refused = server
        .response(
            "triage_transition",
            transition_args(plan, &[x, y], "defer"),
            Some(a),
        )
        .await;
    let no_partial = server.task_now(x).await["revision"] == x["revision"]
        && server.list(plan).await["revision"] == plan["revision"];
    sqlx::query(
        "UPDATE checklist.tickets SET details=details-'active_verification_request_id'
        WHERE project_id=$1 AND id=$2",
    )
    .bind(&server.project)
    .bind(id(y))
    .execute(&server.fixture.pool)
    .await
    .unwrap();
    let ok = data(
        server
            .response(
                "triage_transition",
                transition_args(plan, &[x, y], "defer"),
                Some(a),
            )
            .await,
    );
    (refused, no_partial, ok)
}

async fn check_transition_refusals(
    server: &Server,
    plan: &Value,
    [current_x, current_y]: [&Value; 2],
    x: &Value,
    a: &Credentials,
) -> (Value, bool, Value, Value) {
    let same = data(
        server
            .response(
                "triage_transition",
                transition_args(plan, &[current_x, current_y], "defer"),
                Some(a),
            )
            .await,
    );
    let no_op_unchanged = same["triage"]["revision"] == plan["revision"]
        && server.task_now(x).await["revision"] == current_x["revision"];
    let subset = code(
        &server
            .response(
                "triage_transition",
                transition_args(plan, &[current_x], "block"),
                Some(a),
            )
            .await,
    );
    let mut done_input = transition_args(plan, &[current_x, current_y], "complete");
    done_input["expected_direction_cursors"] =
        json!({id(current_x):"synthetic",id(current_y):"synthetic"});
    assert_eq!(
        code(
            &server
                .response("triage_transition", done_input, Some(a))
                .await
        ),
        "CONTEXT_CHANGE_UNAVAILABLE"
    );
    let no_direction = code(
        &server
            .response(
                "triage_transition",
                transition_args(plan, &[current_x, current_y], "complete"),
                Some(a),
            )
            .await,
    );
    (same, no_op_unchanged, subset, no_direction)
}

async fn race_move_and_cancel(
    server: &Server,
    plan: &Value,
    destination: &Value,
    x: &Value,
    [current_x, current_y]: [&Value; 2],
    a: &Credentials,
) -> Value {
    let move_args = member_args(destination, x, "add");
    let stale_args = transition_args(plan, &[current_x, current_y], "cancel");
    let move_admission = server.admission(a).await;
    let stale_admission = server.admission(a).await;
    let mut blocker = server.fixture.pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut blocker, &server.project)
        .await
        .unwrap();
    let second = tokio::sync::Notify::new();
    // The external waiter observer can outlast the ordinary 500 ms lock budget.
    // Give only these two transactions time to reach the controlled race.
    let moving = server.agent_command(
        "group_membership",
        &move_args,
        a,
        &move_admission,
        Some("4s"),
    );
    let transitioning = async {
        second.notified().await;
        server
            .agent_command(
                "triage_transition",
                &stale_args,
                a,
                &stale_admission,
                Some("4s"),
            )
            .await
    };
    let release = async {
        wait_for_project_waiters(server, 1).await;
        second.notify_one();
        wait_for_project_waiters(server, 2).await;
        blocker.commit().await.unwrap();
    };
    let (moved, conflicted, ()) = tokio::join!(moving, transitioning, release);
    data(moved);
    code(&conflicted)
}

async fn transition_plans(server: &Server) -> (Value, Value, Value, Value, Value) {
    let plan = server.plan("Atomic").await;
    let destination = server.plan("Destination").await;
    let e = server.epic("Stable Epic").await;
    let x = server.task("First", &e).await;
    let y = server.task("Second", &e).await;
    data(server.change(&plan, &x, "add", None).await);
    let plan = data(server.change(&plan, &y, "add", None).await);
    (plan, destination, e, x, y)
}

async fn verify_race_and_cancel(
    server: &Server,
    plan: &Value,
    destination: &Value,
    [x, y]: [&Value; 2],
    [current_x, current_y]: [&Value; 2],
    a: &Credentials,
) -> (bool, Value) {
    let after_race = server.list(plan).await;
    let no_partial_race = after_race["task_ids"] == json!([id(y)])
        && server.list(destination).await["task_ids"] == json!([id(x)])
        && server.task_now(x).await["revision"] == current_x["revision"]
        && server.task_now(y).await["revision"] == current_y["revision"];
    let canceled = data(
        server
            .response(
                "triage_transition",
                transition_args(&after_race, &[current_y], "cancel"),
                Some(a),
            )
            .await,
    );
    (no_partial_race, canceled)
}
