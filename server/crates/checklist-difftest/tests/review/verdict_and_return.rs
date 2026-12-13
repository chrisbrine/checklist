use super::*;

pub(crate) async fn submission() -> Value {
    let case = Case::new().await;
    let task = case.task("Submission").await;
    let attempt = case.claim(&task, 0).await;
    let mut missing = auth(&attempt);
    missing["acceptance_revision"] = 1.into();
    let no_evidence = denied(case.command(0, "work_submit", missing).await);
    let submitted = case
        .submit_evidence(
            &attempt,
            0,
            json!({"kind":"decision","decision":{"text":"Synthetic exact decision"}}),
        )
        .await
        .unwrap();
    let alternative = case.submit(&case.task("Wrong target").await, 0).await;
    let mut wrong = case.selector(&submitted, "review").await;
    wrong["review_request_id"] = alternative["review_request_ids"][0].clone();
    let wrong = denied(case.command(1, "work_claim", wrong).await);
    let ticket = case.ticket(id(&task)).await;
    let request = request(&case, submitted["review_request_ids"][0].as_str().unwrap()).await;
    let manifest = manifest(&case, &submitted).await;
    let decision = &manifest["evidence"]["decision"];
    json!({"missing_evidence":no_evidence,"status":ticket["status_category"],
        "implementation_state":attempt_field(&case,&attempt,"state").await,
        "evidence_kind":manifest["evidence"]["kind"],"decision_text":decision["text"],
        "decision_digest_valid":decision["sha256"] == json!(Digest::hash(decision["text"].as_str().unwrap().as_bytes())),
        "old_authority":case.ended(&attempt,0).await,
        "target_matches_ticket":ticket["current_manifest_id"] == submitted["manifest_id"],
        "request_state":request["state"],"request_target_matches":request["manifest_id"] == submitted["manifest_id"],
        "wrong_ticket_target":wrong})
}

pub(crate) async fn independence() -> Value {
    let case = Case::new().await;
    let task = case.task("Recorded contributors").await;
    let initial = case.claim(&task, 0).await;
    let next = replace_implementation_holder(&case, &task, &initial).await;
    let submitted = case
        .submit_evidence(
            &next,
            2,
            json!({"kind":"decision","decision":{"text":"Synthetic exact decision"}}),
        )
        .await
        .unwrap();
    let selector = case.selector(&submitted, "review").await;
    let prior_holder = denied(case.command(0, "work_claim", selector.clone()).await);
    let accepted_child = denied(case.command(1, "work_claim", selector.clone()).await);
    let current_holder = denied(case.command(2, "work_claim", selector.clone()).await);
    case.command(3, "work_claim", selector).await.unwrap();
    json!({"prior_holder":prior_holder,"accepted_child":accepted_child,"current_holder":current_holder,
        "independent_status":case.status(&task).await})
}

async fn verdict_input(case: &Case, claim: &Value, variant: &str) -> Value {
    match variant {
        "pass" => case.pass_input(claim, 1).await,
        "reject" => verdict(claim, "reject"),
        "reviewer_blocked" => verdict(claim, "blocked"),
        "implementation_blocked" => {
            let mut args = verdict(claim, "blocked");
            args["blocked_on"] = json!("implementation");
            args["reason"] = json!("Implementation data required");
            args
        }
        "not_run" => {
            let mut args = verdict(claim, "not_run");
            args["check"] = json!("Synthetic observation");
            args["reason"] = json!("Missing fixture");
            args
        }
        "evidence_missing" | "unavailable_holder" => {
            let mut args = verdict(claim, "evidence_missing");
            args["reason"] = json!("Supplemental fixture required");
            args
        }
        _ => panic!("unknown verdict fixture {variant}"),
    }
}

pub(crate) async fn verdicts() -> Value {
    let case = Case::new().await;
    let mut projected = serde_json::Map::new();
    for variant in [
        "pass",
        "reject",
        "evidence_missing",
        "not_run",
        "implementation_blocked",
        "reviewer_blocked",
        "unavailable_holder",
    ] {
        let row = observe_verdict(&case, variant).await;
        projected.insert(variant.into(), row);
    }
    Value::Object(projected)
}

pub(crate) async fn return_triage() -> Value {
    let case = Case::new().await;
    let implementing = case
        .orchestrate(2, json!({"action":"start","name":"Implementation Triage"}))
        .await;
    let reviewing = case
        .orchestrate(1, json!({"action":"start","name":"Review Triage"}))
        .await;
    let mut rows = serde_json::Map::new();
    for (name, variant) in [
        ("reject", "reject"),
        ("evidence_missing", "evidence_missing"),
        ("not_run", "not_run"),
        ("implementation_blocked", "implementation_blocked"),
        ("reviewer_blocked", "reviewer_blocked"),
        ("pass", "pass"),
        ("finished", "evidence_missing"),
    ] {
        let row = observe_triage_return(&case, [&implementing, &reviewing], name, variant).await;
        rows.insert(name.into(), row);
    }
    check_same_session_roles(&case, &reviewing).await;
    Value::Object(rows)
}

async fn check_same_session_roles(case: &Case, reviewing: &Value) {
    let task = case.task("Reviewer also holds the return Triage").await;
    case.change_membership(1, reviewing, id(&task), "add").await;
    let submitted = case.submit(&task, 0).await;
    let claim = case.review(&submitted, 1).await;
    let reject = case
        .command(1, "review_record", verdict(&claim, "reject"))
        .await
        .unwrap();
    assert_eq!(
        case.membership_id(&task).await.as_deref(),
        Some(id(reviewing))
    );
    assert_eq!(
        case.notice(&task, &reject).await,
        json!({"count":0,"recipients":[],"saved_id_matches":false})
    );

    check_holder_orchestrator_notice(case).await;
}

pub(crate) async fn ungrouped_return() {
    let case = Case::new().await;
    let reviewing = case
        .orchestrate(1, json!({"action":"start","name":"Review Triage"}))
        .await;
    for variant in [
        "evidence_missing",
        "reject",
        "not_run",
        "implementation_blocked",
    ] {
        check_ungrouped_return(&case, &reviewing, variant).await;
    }
}

pub(crate) async fn gates() -> Value {
    let case = Case::new().await;
    sqlx::query("UPDATE checklist.projects SET details=jsonb_build_object('policy',jsonb_build_object('required_gates',jsonb_build_array('review','human_approval'))) WHERE id=$1")
        .bind(PROJECT).execute(&case.fixture.pool).await.unwrap();
    let task = case.task("Two required gates").await;
    let attempt = case.claim(&task, 0).await;
    let sha = Digest::hash(b"Synthetic immutable candidate");
    let artifact = "synthetic-candidate";
    install_gate_artifact(&case, &task, artifact, &sha).await;
    let submitted = case
        .submit_evidence(
            &attempt,
            0,
            json!({"kind":"artifact","artifact_refs":[{"artifact_id":artifact,"sha256":sha}]}),
        )
        .await
        .unwrap();
    assert_frozen_original(&case, &submitted, artifact, &sha).await;
    let (review_claim, first, after_first) = pass_first_gate(&case, &submitted, &task).await;
    let selector = case.selector(&submitted, "human_approval").await;
    approve_human_gate(&case, &task, &submitted, &selector, artifact, &sha).await;
    json!({"first_status":after_first,"first_completed":first["completion"]["completed"],
        "first_waiting_for":first["completion"]["waiting_for"],"first_claim_ended":case.ended(&review_claim,1).await,
        "last_status":case.status(&task).await,"required_gates":manifest(&case,&submitted).await["required_gates"]})
}

async fn assert_frozen_original(case: &Case, submitted: &Value, artifact: &str, sha: &Digest) {
    let frozen = manifest(case, submitted).await;
    let original = &frozen["inspection_snapshots"][0];
    assert_eq!(original["attachment_id"], artifact);
    assert_eq!(original["attachment_revision"], 1);
    assert_eq!(original["object_version"], 1);
    assert_eq!(original["sha256"], json!(sha));
}

pub(super) async fn install_gate_artifact(case: &Case, task: &Value, artifact: &str, sha: &Digest) {
    let object = Uuid::new_v4();
    sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size)
        VALUES ($1,$2,1,$3,$2,'candidate.txt','managed','available',$4,29)")
        .bind(PROJECT).bind(artifact).bind(id(task)).bind(sha.as_bytes()).execute(&case.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
        object_key,display_name,size,sha256,state,created_at,updated_at)
        VALUES($1,$1,$2,$3,'original',1,1,'fixture','synthetic-candidate.txt','candidate.txt',29,$4,'available',
          statement_timestamp(),statement_timestamp())")
        .bind(object).bind(PROJECT).bind(id(task)).bind(sha.as_bytes()).execute(&case.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
        VALUES($1,'attachment',$2,'original',$3,$4,true)")
        .bind(object).bind(artifact).bind(PROJECT).bind(id(task)).execute(&case.fixture.pool).await.unwrap();
}

async fn approve_human_gate(
    case: &Case,
    task: &Value,
    submitted: &Value,
    selector: &Value,
    artifact: &str,
    sha: &Digest,
) {
    bind_human_gate_request(case, task, submitted, selector, artifact, sha).await;
    let request = "review-human-request";
    let response = "review-human-response";
    record_human_answer(case, request, response, sha).await;
}

async fn record_human_answer(
    case: &Case,
    request: &'static str,
    response: &'static str,
    sha: &Digest,
) {
    let args = json!({"request_id":request,"target_sha256":sha,"answers":[{"question_id":"approve","result":"approved"}]});
    let signed = sign_command(&case.fixture, "human_request_answer", Some(PROJECT), &args).await;
    let result = case.fixture.service.submit_owner(&case.fixture.owner.access_token,
        signed.command("human_request_answer",Some(PROJECT),&args),|db,proof| {
            let payload = args.clone();
            Box::pin(async move {
                checklist_store_core::lock_project_work(db,PROJECT).await?;
                sqlx::query("INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,
                    proof_id,created_at,payload) VALUES($1,$2,$3,1,1,'owner_verified',$4,statement_timestamp(),$5)")
                    .bind(PROJECT).bind(response).bind(request).bind(proof.proof_id()).bind(payload).execute(&mut *db).await?;
                let result = review::apply_human_answer(db,PROJECT,request,response,&proof).await.map_err(map_error)?;
                Ok(persist(result))
            })
        }).await.unwrap();
    assert_eq!(receipt_body(result)["completion"]["completed"], true);
}

pub(crate) async fn reentry() -> Value {
    let case = Case::new().await;
    let task = case.task("Reentry and finding").await;
    let first = case.submit(&task, 0).await;
    let old = case.review(&first, 1).await;
    let rejected = reject_with_finding(&case, &old).await;
    let finding = &rejected["findings"][0];
    let second = case.submit(&task, 0).await;
    let unclaimed = case.ticket(id(&task)).await["active_attempt_id"].is_null();
    let replacement = case.review(&second, 2).await;
    let (unresolved, disposition) = resolve_finding(&case, &replacement, &second, finding).await;
    json!({"fresh_target":first["manifest_id"]!=second["manifest_id"],
        "fresh_request":first["review_request_ids"][0]!=second["review_request_ids"][0],
        "no_previous_reviewer_claim":unclaimed,"old_reviewer_authority":case.ended(&old,1).await,
        "replacement_is_different":replacement["session_id"]==case.agents[2].issuer_id,
        "unresolved_refusal":unresolved,"finding_state":disposition,"status":case.status(&task).await})
}

async fn replace_implementation_holder(case: &Case, task: &Value, initial: &Value) -> Value {
    let mut delegation = auth(initial);
    delegation["child_session_id"] = json!(case.agents[1].issuer_id);
    delegation["purpose"] = json!("Synthetic accepted contributor");
    let offer = case.command(0, "work_delegate", delegation).await.unwrap();
    let child = case
        .command(1, "work_child_accept", json!({"delegation_id":id(&offer)}))
        .await
        .unwrap();
    let mut release = auth(&child);
    release["reason"] = json!("Synthetic delegated implementation complete");
    case.command(1, "work_release", release).await.unwrap();
    let current = case.ticket(id(task)).await;
    case.command(
        2,
        "work_takeover",
        json!({"task_id":id(task),"expected_revision":current["revision"],
        "reason":"Synthetic replacement holder"}),
    )
    .await
    .unwrap()
}

async fn observe_verdict(case: &Case, variant: &str) -> Value {
    let author = if variant == "unavailable_holder" {
        3
    } else {
        0
    };
    let task = case.task(variant).await;
    let submitted = case.submit(&task, author).await;
    let claim = case.review(&submitted, 1).await;
    let args = verdict_input(case, &claim, variant).await;
    if variant == "unavailable_holder" {
        sqlx::query("UPDATE checklist.sessions SET state='ended',ended_at=statement_timestamp() WHERE id=$1")
            .bind(&case.agents[author].issuer_id).execute(&case.fixture.pool).await.unwrap();
    }
    let (first, replay) = record_verdict_and_replay(case, &args).await;
    let mut row = observe_recorded_verdict(case, &task, &claim, author, [&first, &replay]).await;
    if variant == "reviewer_blocked" {
        case.review(&submitted, 2).await;
        row["another_reviewer_can_claim"] = true.into();
    } else if variant == "unavailable_holder" {
        case.claim(&task, 2).await;
        row["another_implementer_can_claim"] = true.into();
    }
    row
}

async fn observe_triage_return(
    case: &Case,
    [implementing, reviewing]: [&Value; 2],
    name: &str,
    variant: &str,
) -> Value {
    let (task, claim) = arrive_in_review(case, [implementing, reviewing], name).await;
    let args = verdict_input(case, &claim, variant).await;
    let (first, replay) = record_verdict_and_replay(case, &args).await;
    let membership = match case.membership_id(&task).await.as_deref() {
        Some(group) if group == id(implementing) => "implementation",
        Some(group) if group == id(reviewing) => "review",
        None => "none",
        Some(group) => panic!("unexpected membership {group}"),
    };
    let notice = case.notice(&task, &first).await;
    json!({"status":case.status(&task).await,"membership":membership,"notice":notice,"replay_equal":first==replay})
}

async fn record_verdict_and_replay(case: &Case, args: &Value) -> (Value, Value) {
    let admission = case
        .fixture
        .service
        .mint(&case.agents[1].access_token, Audience::Agent)
        .await
        .unwrap();
    let first = case.verdict_receipt(1, &admission, args).await;
    let replay = case.verdict_receipt(1, &admission, args).await;
    (first, replay)
}

async fn check_holder_orchestrator_notice(case: &Case) {
    let implementing = case
        .orchestrate(
            0,
            json!({"action":"start","name":"Holder also orchestrates"}),
        )
        .await;
    let task = case.task("One copy for both recipient roles").await;
    let submitted = case.submit(&task, 0).await;
    let claim = case.review(&submitted, 1).await;
    let args = verdict_input(case, &claim, "evidence_missing").await;
    let returned = case.command(1, "review_record", args).await.unwrap();
    assert_eq!(
        case.membership_id(&task).await.as_deref(),
        Some(id(&implementing))
    );
    assert_eq!(
        case.notice(&task, &returned).await,
        json!({"count":1,"recipients":["holder"],"saved_id_matches":true})
    );
}

async fn check_ungrouped_return(case: &Case, reviewing: &Value, variant: &str) {
    let task = case.task(variant).await;
    let submitted = case.submit(&task, 0).await;
    assert_eq!(case.membership_id(&task).await, None);
    let claim = case.review(&submitted, 1).await;
    assert_eq!(
        case.membership_id(&task).await.as_deref(),
        Some(id(reviewing))
    );
    let first = case
        .command(
            1,
            "review_record",
            verdict_input(case, &claim, variant).await,
        )
        .await
        .unwrap();
    assert_ungrouped_outcome(case, &task, &first, variant).await;
}

async fn bind_human_gate_request(
    case: &Case,
    task: &Value,
    submitted: &Value,
    selector: &Value,
    artifact: &str,
    sha: &Digest,
) {
    let request = "review-human-request";
    let mut db = case.fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
          form_revision,target_attachment_id,target_manifest_id,target_digest,blocking,state,created_at,form)
        VALUES($1,$2,1,$3,'owner','fixture-owner',1,$4,$5,$6,true,'pending',statement_timestamp(),$7)")
        .bind(PROJECT).bind(request).bind(id(task)).bind(artifact).bind(submitted["manifest_id"].as_str())
        .bind(sha.as_bytes()).bind(json!({"questions":[{"id":"approve","type":"approval"}]}))
        .execute(&mut *db).await.unwrap();
    checklist_store_core::lock_project_work(&mut db, PROJECT)
        .await
        .unwrap();
    review::bind_human_gate(
        &mut db,
        PROJECT,
        request,
        selector["review_request_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    db.commit().await.unwrap();
}

async fn pass_first_gate(case: &Case, submitted: &Value, task: &Value) -> (Value, Value, String) {
    let review_claim = case.review(submitted, 1).await;
    let first = case
        .command(1, "review_record", case.pass_input(&review_claim, 1).await)
        .await
        .unwrap();
    let after_first = case.status(task).await;
    (review_claim, first, after_first)
}

async fn reject_with_finding(case: &Case, old: &Value) -> Value {
    let mut reject = verdict(old, "reject");
    reject["findings"] = json!([{"client_ref":"defect","description":"Synthetic decision needs correction",
        "severity":"blocking","evidence_refs":[]}]);
    case.command(1, "review_record", reject).await.unwrap()
}

async fn resolve_finding(
    case: &Case,
    replacement: &Value,
    second: &Value,
    finding: &Value,
) -> (&'static str, String) {
    let mut pass = case.pass_input(replacement, 2).await;
    let unresolved = denied(case.command(2, "review_record", pass.clone()).await);
    let current = manifest(case, second).await;
    pass["finding_resolutions"] = json!([{"finding_id":id(finding),"disposition":"resolved","reason":"Corrected target inspected",
        "evidence_refs":[{"decision_sha256":current["evidence"]["decision"]["sha256"]}]}]);
    pass["findings"] = json!([{"client_ref":"advice","description":"Optional improvement","severity":"advice","evidence_refs":[]}]);
    case.command(2, "review_record", pass).await.unwrap();
    let disposition: String =
        sqlx::query_scalar("SELECT state FROM checklist.findings WHERE project_id=$1 AND id=$2")
            .bind(PROJECT)
            .bind(id(finding))
            .fetch_one(&case.fixture.pool)
            .await
            .unwrap();
    (unresolved, disposition)
}

async fn observe_recorded_verdict(
    case: &Case,
    task: &Value,
    claim: &Value,
    author: usize,
    [first, replay]: [&Value; 2],
) -> Value {
    let state = case.ticket(id(task)).await;
    let request = request(case, claim["review_request_id"].as_str().unwrap()).await;
    let route = &first["implementation_return"];
    json!({"status":state["status_category"],"attempt_state":attempt_field(case,claim,"state").await,
        "request_state":request["state"],"completed":first["completion"]["completed"],
        "has_active_attempt":!state["active_attempt_id"].is_null(),"has_target":!state["current_manifest_id"].is_null(),
        "return_state":route["state"],"returned_to_implementer":route["session_id"] == case.agents[author].issuer_id,
        "no_disclosed_token":route["claim_token"].is_null(),"replay_equal":first==replay,
        "old_authority":case.ended(claim,1).await})
}

async fn arrive_in_review(
    case: &Case,
    [implementing, reviewing]: [&Value; 2],
    name: &str,
) -> (Value, Value) {
    let task = case.task(name).await;
    case.change_membership(2, implementing, id(&task), "add")
        .await;
    let submitted = case.submit(&task, 0).await;
    let claim = case.review(&submitted, 1).await;
    assert_eq!(
        case.membership_id(&task).await.as_deref(),
        Some(id(reviewing))
    );
    if name == "finished" {
        case.orchestrate(
            2,
            json!({"action":"finish","triage_id":id(implementing),
            "expected_revision":case.triage_revision(implementing).await}),
        )
        .await;
    }
    (task, claim)
}

async fn assert_ungrouped_outcome(case: &Case, task: &Value, first: &Value, variant: &str) {
    assert_eq!(
        case.membership_id(task).await,
        None,
        "{variant} kept the review Triage"
    );
    let (status, notice) = if variant == "reject" {
        (
            "queued",
            json!({"count":0,"recipients":[],"saved_id_matches":false}),
        )
    } else {
        (
            "active",
            json!({"count":1,"recipients":["holder"],"saved_id_matches":true}),
        )
    };
    assert_eq!(case.status(task).await, status);
    assert_eq!(case.notice(task, first).await, notice);
}
