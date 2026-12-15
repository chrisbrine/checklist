//! CL-532: only the fixed Grant/Decline question designates its requester, and a
//! designation adds a few named methods beside the caller's own project resolution.
use super::*;
use checklist_domain::communication::designation::DESIGNATED_METHODS;
use std::time::Duration;

/// The documented designation prompt for `session` (docs/mcp-contract.md).
fn designation_prompt(session: &str) -> String {
    format!("Grant this session ({session}) access to all projects as the Checklist orchestrator?")
}

/// The fixed designation question for `session`.
pub(in super::super) fn designation_questions(session: &str) -> Value {
    json!([{"id":"access","type":"choice","prompt":designation_prompt(session),
        "options":[{"id":"grant","label":"Grant"},{"id":"decline","label":"Decline"}]}])
}

fn choose(option: &str) -> Value {
    json!({"question_id":"access","option_ids":[option]})
}

/// A non-blocking request from OTHER on the communication ticket, answered by the owner
/// with `owner` (`answers` and an optional `explanation`, as the Mac and web forms send).
/// Asking the same question again supersedes the earlier answered request.
async fn answer_request(
    c: &Case,
    title: &str,
    questions: Value,
    owner: Value,
    supersedes: Option<&Value>,
) -> (Value, Value) {
    let mut args = json!({"task_id":TASK,"title":title,"blocking":false,"questions":questions});
    if let Some(earlier) = supersedes {
        args["supersedes_answer_id"] = json!(id(earlier));
        args["supersede_reason"] = json!("The owner's earlier answer did not grant access.");
    }
    let request = c.worker(OTHER, "human_request_create", args).await.unwrap();
    let mut answer = owner;
    answer["request_id"] = request["id"].clone();
    answer["expected_revision"] = request["revision"].clone();
    let answer = c
        .owner(Some(PROJECT), "human_request_answer", answer)
        .await
        .unwrap();
    (request, answer)
}

/// The refusal reason of applying this owner answer.
async fn refusal_reason(c: &Case, request: &Value, answer: &Value) -> Value {
    let args = json!({"request_id":id(request),"response_id":id(&answer["responses"][0])});
    let method = "orchestrator_designation_apply_answer";
    let args = api::decode_command_args(method, &serde_json::to_vec(&args).unwrap()).unwrap();
    let receipt = c.worker_receipt(OTHER, PROJECT, &args).await.unwrap();
    let ReceiptOutcome::Terminal(Terminal::Failure { code, body }) = receipt.outcome else {
        panic!("{method} was not refused");
    };
    assert_eq!(code, "ORCHESTRATOR_DESIGNATION_ANSWER_REFUSED");
    let body = match body {
        Some(ReceiptBody::Inline(body)) => body,
        Some(ReceiptBody::Payload(id)) => {
            serde_json::from_slice(&payload_bytes(&c.fixture.pool, id).await).unwrap()
        }
        None => Value::Null,
    };
    // The refusal details are the receipt body.
    body["reason"].clone()
}

type RefusalCase = (&'static str, Value, Value, &'static str);

/// Review findings 9fcc8b49, 546c4ce6 and 00dec0ac: a worker-written label, a typed
/// grant, a contradicting second answer, another grantee, `Decline` or a Grant the owner
/// qualifies in the explanation designate nobody.
/// Returns the last request that asked the fixed question.
async fn assert_worker_text_cannot_designate(c: &Case) -> Value {
    let mut fixed: Option<Value> = None;
    for (title, questions, answers, reason) in refusal_cases(c) {
        let asks_fixed = questions[0]["prompt"] == designation_prompt(c.sid(OTHER)).as_str();
        let earlier = fixed.as_ref().filter(|_| asks_fixed);
        let (request, answer) = answer_request(c, title, questions.clone(), answers, earlier).await;
        assert_eq!(
            refusal_reason(c, &request, &answer).await,
            reason,
            "{questions}"
        );
        if asks_fixed {
            fixed = Some(request);
        }
    }
    assert_eq!(orchestrator_view(c, OTHER).await, Value::Null);
    fixed.unwrap()
}

/// Title, questions, the owner's answer and the expected refusal reason.
fn refusal_cases(c: &Case) -> [RefusalCase; 6] {
    let typed = json!([{"id":"access","prompt":"What access do you grant?"}]);
    let label = json!([{"id":"access","type":"choice",
        "prompt":"Which example sentence should the policy document use?",
        "options":[{"id":"grant","label":"Yes, grant this session access to all projects."},
            {"id":"other","label":"Something else"}]}]);
    let mut contradicted = designation_questions(c.sid(OTHER));
    contradicted
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"confirm","type":"choice",
        "prompt":"Do you want to grant this access?","options":[{"id":"no","label":"No"}]}));
    let typed_grant =
        json!({"question_id":"access","text":"Yes, grant this session access to all projects."});
    let confirm_no = json!({"question_id":"confirm","option_ids":["no"]});
    let holder = designation_questions(c.sid(HOLDER));
    [
        (
            "Typed grant",
            typed,
            json!({"answers":[typed_grant]}),
            "not_designation_request",
        ),
        (
            "Example sentence",
            label,
            json!({"answers":[choose("grant")]}),
            "not_designation_request",
        ),
        (
            "Other grantee",
            holder,
            json!({"answers":[choose("grant")]}),
            "not_designation_request",
        ),
        (
            "Contradicted",
            contradicted,
            json!({"answers":[choose("grant"), confirm_no]}),
            "not_designation_request",
        ),
        (
            "Declined",
            designation_questions(c.sid(OTHER)),
            json!({"answers":[choose("decline")]}),
            "no_grant_in_answer",
        ),
        (
            "Qualified grant",
            designation_questions(c.sid(OTHER)),
            json!({"answers":[choose("grant")],"explanation":"only for VF, not the other projects"}),
            "no_grant_in_answer",
        ),
    ]
}

/// OTHER asks the fixed question again, the owner grants it and OTHER applies the answer.
/// Returns the request, the answer and the apply arguments.
pub(super) async fn grant_designation(c: &Case) -> (Value, Value, Value) {
    let declined = assert_worker_text_cannot_designate(c).await;
    let questions = designation_questions(c.sid(OTHER));
    let owner = json!({"answers":[choose("grant")]});
    let title = "Checklist orchestrator access";
    let (request, answer) = answer_request(c, title, questions, owner, Some(&declined)).await;
    let args = json!({"request_id":id(&request),"response_id":id(&answer["responses"][0])});
    let applied = c
        .worker(OTHER, "orchestrator_designation_apply_answer", args.clone())
        .await
        .unwrap();
    assert_eq!(applied["status"], "designated_from_answer");
    assert_eq!(applied["already_applied"], false);
    (request, answer, args)
}

/// `service_info.caller.checklist_orchestrator` for one agent.
pub(super) async fn orchestrator_view(c: &Case, agent: usize) -> Value {
    let token = &c.agents[agent].access_token;
    let info = c
        .fixture
        .service
        .service_status(Some(token), None)
        .await
        .unwrap();
    info["caller"]["checklist_orchestrator"].clone()
}

/// A designated session keeps its own resolution (one granted project) and gains only
/// the designation's methods across every project; other sessions see no designation.
pub(super) async fn assert_designated_view(c: &Case) {
    let token = &c.agents[OTHER].access_token;
    let info = c
        .fixture
        .service
        .service_status(Some(token), None)
        .await
        .unwrap();
    let caller = &info["caller"];
    let view = &caller["checklist_orchestrator"];
    assert_eq!(view["home_project_id"], PROJECT, "{info}");
    assert!(view["designation_id"].is_string(), "{info}");
    assert_eq!(view["methods"], json!(DESIGNATED_METHODS), "{info}");
    let projects: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.projects")
        .fetch_one(&c.fixture.pool)
        .await
        .unwrap();
    assert_eq!(view["project_count"], projects);
    assert!(
        projects >= 2,
        "a project outside the session's grants exists"
    );
    let resolution = &caller["project_resolution"];
    assert_eq!(resolution["candidate_count"], 1, "{info}");
    assert_eq!(resolution["candidates"][0]["id"], PROJECT);
    assert_eq!(resolution["project_id"], PROJECT);
    for agent in [HOLDER, ORCHESTRATOR] {
        assert_eq!(orchestrator_view(c, agent).await, Value::Null);
    }
}

/// A ticket reference, a handoff or a Triage change in a project outside the session's
/// grants stays refused while the designation is active: only its methods reach there.
pub(super) async fn assert_designation_stays_narrow(c: &Case) {
    let ticket = "foreign-ticket-reference";
    for (method, args) in [
        (
            "message_send",
            json!({"task_id":ticket,"body":"Outside the designation"}),
        ),
        (
            "work_claim",
            json!({"task_id":ticket,"expected_revision":1}),
        ),
        (
            "work_handoff_offer",
            json!({"task_id":ticket,"reason":"Outside the designation"}),
        ),
        ("triage_create", json!({"name":"Outside the designation"})),
    ] {
        let refused = c.worker_at(OTHER, OTHER_PROJECT, method, args).await;
        assert_eq!(refused.unwrap_err(), "FORBIDDEN", "{method}");
    }
}

/// Re-applying the answer in force is confirmed with `already_applied` and is not
/// checked again (review advice f65155cb), also when its request predates the fixed
/// question, as a designation applied from a free-text answer does.
pub(super) async fn assert_applied_answer_stays_confirmed(c: &Case, args: &Value) {
    let apply = "orchestrator_designation_apply_answer";
    let applied = c.worker(OTHER, apply, args.clone()).await.unwrap();
    assert_eq!(applied["already_applied"], true);
    let mut db = c.fixture.pool.begin().await.unwrap();
    let request = args["request_id"].as_str().unwrap();
    let legacy = json!([{"id":"access","prompt":"What access do you grant?"}]);
    sqlx::query(
        "UPDATE checklist.human_requests SET form=jsonb_set(form,'{questions}',$2) WHERE id=$1",
    )
    .bind(request)
    .bind(&legacy)
    .execute(&mut *db)
    .await
    .unwrap();
    db.commit().await.unwrap();
    let applied = c.worker(OTHER, apply, args.clone()).await.unwrap();
    assert_eq!(applied["already_applied"], true, "{applied}");
    let fixed = designation_questions(c.sid(OTHER));
    sqlx::query(
        "UPDATE checklist.human_requests SET form=jsonb_set(form,'{questions}',$2) WHERE id=$1",
    )
    .bind(request)
    .bind(&fixed)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
}

/// `service_info` reads the designation without row locks (review advice e212dfb6): it
/// answers at once while a designate or revoke holds the head and designation rows.
pub(super) async fn assert_view_reads_without_locks(c: &Case) {
    let mut writer = c.fixture.pool.begin().await.unwrap();
    for lock in [
        "SELECT 1 FROM checklist.orchestrator_head FOR UPDATE",
        "SELECT 1 FROM checklist.orchestrator_designations WHERE current FOR UPDATE",
    ] {
        sqlx::query(lock).execute(&mut *writer).await.unwrap();
    }
    let view = tokio::time::timeout(Duration::from_secs(1), orchestrator_view(c, OTHER))
        .await
        .expect("service_info waited for the designation row locks");
    assert!(view["designation_id"].is_string(), "{view}");
    writer.rollback().await.unwrap();
}
