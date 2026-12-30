//! A Fleet snapshot is a roster claim. Only authenticated uploads identify reporters.
use crate::{
    identity_fixture::PROJECT,
    runner_publication::publish,
    scenarios::{Case, auth, denied, id},
};
use checklist_store_runtime::review;
use serde_json::{Value, json};

async fn task(case: &Case) -> Value {
    let task = case.task("Council proof").await;
    let acceptance =
        json!([{"text":"Check the rubric","required_council":"full","required_proof":["test"]}]);
    sqlx::query("UPDATE checklist.tickets SET details=details||jsonb_build_object('acceptance',$3::jsonb) WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(id(&task)).bind(acceptance).execute(&case.fixture.pool).await.unwrap();
    sqlx::query("UPDATE checklist.projects SET details=details||jsonb_build_object('policy',$2::jsonb) WHERE id=$1")
        .bind(PROJECT)
        .bind(json!({"allowed_providers":["codex","claude","gemini"]}))
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    task
}

fn snapshot(target: &Value) -> Value {
    let members: Vec<_> = [
        ("codex.primary", "codex", "reasoningEffort"),
        ("codex.secondary", "codex", "reasoningEffort"),
        ("claude.primary", "claudeAgent", "effort"),
        ("gemini.primary", "antigravity", "thought_level"),
    ]
    .into_iter()
    .map(|(role, driver, option)| {
        json!({
            "role":role,"model":format!("fixture-{role}"),"driverKind":driver,
            "providerInstanceId":driver,"effort":"medium","effortOption":option
        })
    })
    .collect();
    json!({"schemaVersion":1,"profile":"full","targetRevision":target,
        "registryRevision":"fixture-1","members":members,"warnings":["check role pin"]})
}

async fn pin(case: &Case, claim: &Value, target: &Value) -> Value {
    let mut cp = auth(claim);
    cp["progress"] = json!("Plan review");
    cp["council"] = json!({"profile":"mini"});
    assert_eq!(
        denied(case.command(0, "work_checkpoint", cp.clone()).await),
        "INVALID_INPUT"
    );
    cp["council"]["profile"] = json!("full");
    let pending = case
        .command(0, "work_checkpoint", cp.clone())
        .await
        .unwrap();
    cp["council"] = snapshot(target);
    let pinned = case
        .command(0, "work_checkpoint", cp.clone())
        .await
        .unwrap();
    let round = &pinned["council"];
    assert!(pending["council"].get("round_id").is_none());
    assert_eq!(round["request_id"], pending["council"]["request_id"]);
    assert_eq!(round["snapshot"], cp["council"]);
    cp["council"]["registryRevision"] = json!("fixture-2");
    assert_eq!(
        denied(case.command(0, "work_checkpoint", cp).await),
        "INVALID_INPUT"
    );
    round.clone()
}

async fn submission(
    case: &Case,
    task: &Value,
    claim: &Value,
    round: &Value,
    agents: [usize; 4],
    artifact: &Value,
) -> Value {
    let mut args = auth(claim);
    let mut reports = Vec::new();
    let mut refs = Vec::new();
    for (agent, member) in agents
        .into_iter()
        .zip(round["snapshot"]["members"].as_array().unwrap())
    {
        let role = member["role"].as_str().unwrap();
        let desc = format!(
            "council {} {role} 9/10",
            round["round_id"].as_str().unwrap()
        );
        let report = publish(case, task, agent, &desc, "attachment_add").await;
        let mut row = json!({"artifact_id":report["attachment_id"],"sha256":report["sha256"]});
        refs.push(row.clone());
        row["role"] = json!(role);
        row["outcome"] = json!("9/10");
        reports.push(row);
    }
    args["evidence_manifest"] = json!({"kind":"artifact","artifact_refs":refs,
        "checks":[{"name":"suite","result":"passed"}],
        "council":{"round_id":round["round_id"],"results":reports}});
    args["evidence_manifest"]["artifact_refs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"artifact_id":artifact["attachment_id"],"sha256":artifact["sha256"]}));
    args["acceptance_revision"] = json!(1);
    args["acceptance_evidence"] =
        json!([{"item":0,"evidence_refs":[{"kind":"check","name":"suite"}]}]);
    args
}

#[checklist_test_pg::pg_test]
async fn council_reports_are_bound_and_never_replace_a_verdict() {
    let case = Case::with_providers(["codex", "codex", "codex", "claude", "gemini"]).await;
    let task = task(&case).await;
    let claim = case.claim(&task, 0).await;
    let artifact = publish(&case, &task, 0, "Target", "attachment_add").await;
    let round = pin(&case, &claim, &artifact["sha256"]).await;
    for (agents, code) in [
        ([0, 2, 3, 4], "REVIEW_INDEPENDENCE"),
        ([1, 1, 3, 4], "REVIEW_INDEPENDENCE"),
        ([1, 3, 2, 4], "POLICY_DENIED"),
    ] {
        let args = submission(&case, &task, &claim, &round, agents, &artifact).await;
        assert_eq!(denied(case.command(0, "work_submit", args).await), code);
    }
    let args = submission(&case, &task, &claim, &round, [1, 2, 3, 4], &artifact).await;
    let mut bad = args.clone();
    bad["evidence_manifest"]
        .as_object_mut()
        .unwrap()
        .remove("council");
    assert_eq!(
        denied(case.command(0, "work_submit", bad).await),
        "INVALID_INPUT"
    );
    let mut bad = args.clone();
    bad["evidence_manifest"]["council"]["results"][2]["outcome"] = json!("10/10");
    assert_eq!(
        denied(case.command(0, "work_submit", bad).await),
        "INVALID_INPUT"
    );
    let mut bad = args.clone();
    bad["acceptance_evidence"] = json!([{"item":0,"limitation":"Council only"}]);
    assert_eq!(
        denied(case.command(0, "work_submit", bad).await),
        "ACCEPTANCE_EVIDENCE_MISSING"
    );
    verify_independent_review(&case, &task, &round, args).await;
}

async fn verify_independent_review(case: &Case, task: &Value, round: &Value, args: Value) {
    let submitted = case.command(0, "work_submit", args).await.unwrap();
    assert_eq!(case.status(task).await, "review");
    let selector = case.selector(&submitted, "review").await;
    assert_eq!(
        denied(case.command(0, "work_claim", selector.clone()).await),
        "REVIEW_INDEPENDENCE"
    );
    check_pinned_evidence(case, &selector, round).await;
    let review = case.command(2, "work_claim", selector).await.unwrap();
    let pass = case.pass_input(&review, 2).await;
    case.command(2, "review_record", pass).await.unwrap();
    assert_eq!(case.status(task).await, "done");
}

async fn check_pinned_evidence(case: &Case, selector: &Value, round: &Value) {
    let mut db = case.fixture.pool.acquire().await.unwrap();
    let request = selector["review_request_id"].as_str().unwrap();
    let context = review::context(&mut db, PROJECT, request, selector, &case.subject(2))
        .await
        .unwrap();
    let evidence = &context["target_manifest"]["evidence"]["council"];
    assert_eq!(evidence["snapshot"], round["snapshot"]);
    assert_eq!(
        evidence["results"][1]["session_id"],
        case.agents[2].issuer_id
    );
    assert_eq!(
        context["review_contract"]["acceptance"][0]["required_council"],
        "full"
    );
}
