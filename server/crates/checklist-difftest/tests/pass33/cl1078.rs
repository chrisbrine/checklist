//! A real implementation and review transition must match the advisory result.
use super::harness::{Mcp, PROJECT, Pass33Env, TASK_A1, TASK_A2, TASK_A3, TRIAGE_A, Value, json};

const METHOD: &str = "triage_parallel_suggest";

async fn complete(env: &Pass33Env, a: &mut Mcp, b: &mut Mcp, id: &str) {
    let (att, token, _) = env.claim_ticket(a, PROJECT, id, json!([]), json!([])).await;
    let (manifest, request, _) = env
        .submit_with_report(a, PROJECT, id, (&att, &token), "Completion impact")
        .await;
    let (review, proof) = env.claim_review(b, PROJECT, id, &request, &manifest).await;
    env.record_pass_verdict(
        b,
        PROJECT,
        (id, &request, &manifest),
        (&review, &proof, &env.worker_b.issuer_id),
        None,
    )
    .await;
}

fn request(ids: Value) -> Value {
    json!({"project_id":PROJECT,"triage_id":TRIAGE_A,"impact_task_ids":ids,
        "proposed_scopes":[{"task_id":TASK_A3,
            "file_scopes":[{"path":"src/isolated.rs","access":"write"}]}]})
}

#[checklist_test_pg::pg_test]
async fn cl1078_named_completions_predict_real_pickup() {
    let (env, mut a, mut b) = started_pair().await;
    for id in [TASK_A1, TASK_A2] {
        env.add_to_triage(&mut a, PROJECT, TRIAGE_A, id).await;
        env.link_prereq(&mut a, PROJECT, TASK_A3, id, true).await;
    }
    // A3 is in this project but outside the selected Triage.
    let old = env
        .ok(
            &mut a,
            METHOD,
            json!({"project_id":PROJECT,"triage_id":TRIAGE_A}),
        )
        .await;
    assert!(old.get("impact").is_none());
    env.err(&mut a, METHOD, request(json!([TASK_A3]))).await;
    let one = env.ok(&mut a, METHOD, request(json!([TASK_A1]))).await;
    assert_eq!(one["impact"]["dependency_clear_count"], 0);
    assert_eq!(
        one["impact"]["direct"][0]["remaining_required"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let both = env
        .ok(&mut a, METHOD, request(json!([TASK_A1, TASK_A2])))
        .await;
    assert_eq!(both["impact"]["dependency_clear_count"], 1);
    assert_eq!(
        both["impact"]["pickup_candidate_count"], 1,
        "{}",
        both["impact"]
    );
    assert_eq!(both["impact"]["direct"][0]["task_id"], TASK_A3);
    assert_eq!(both["claims_created"], 0);
    let mut stale = request(json!([TASK_A1]));
    stale["expected_triage_revision"] = json!(99999);
    let rejected = env.ok(&mut a, METHOD, stale).await;
    assert_eq!(rejected["refresh_required"], true);
    assert!(rejected.get("impact").is_none());
    complete(&env, &mut a, &mut b, TASK_A1).await;
    let after = env.ok(&mut a, METHOD, request(json!([TASK_A2]))).await;
    assert_eq!(after["impact"]["direct"], both["impact"]["direct"]);
    complete(&env, &mut a, &mut b, TASK_A2).await;
    assert_eq!(both["impact"]["file_access_verified"], false);
    verify_unbound_client(&env, &mut a).await;
}

async fn verify_unbound_client(env: &Pass33Env, a: &mut Mcp) {
    let task = env
        .ok(
            a,
            "task_get",
            json!({"project_id":PROJECT,"task_id":TASK_A3}),
        )
        .await;
    let refused = env
        .err(
            a,
            "work_claim",
            json!({"project_id":PROJECT,"task_id":TASK_A3,
        "expected_revision":task["revision"],"phase":"implementation",
        "file_scopes":[{"path":"src/isolated.rs","access":"write"}]}),
        )
        .await;
    assert_eq!(refused["error"]["code"], "FILE_ACCESS_REQUIRED");
    env.claim_ticket(a, PROJECT, TASK_A3, json!([]), json!([]))
        .await;
}

#[checklist_test_pg::pg_test]
async fn cl1078_capacity_requires_complete_membership() {
    let (env, mut a, mut b) = started_pair().await;
    env.add_to_triage(&mut a, PROJECT, TRIAGE_A, TASK_A1).await;
    env.link_prereq(&mut a, PROJECT, TASK_A3, TASK_A1, true)
        .await;
    sqlx::query(
        "WITH added AS (
            INSERT INTO checklist.tickets
                (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
            SELECT $1,'extra-'||n,'EX-'||n,1,$2,'queued','Extra','Fixture','work','normal','ready',details
            FROM checklist.tickets CROSS JOIN generate_series(1,199) AS n
            WHERE project_id=$1 AND id=$3 RETURNING id)
         INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
         SELECT $1,id,1,$4,id,now() FROM added",
    ).bind(PROJECT).bind(super::harness::EPIC_A).bind(TASK_A1).bind(TRIAGE_A)
        .execute(&env.fixture.pool).await.unwrap();
    let mut input = request(json!([TASK_A1]));
    input["max_parallel"] = json!(1);
    let full = env.ok(&mut a, METHOD, input.clone()).await;
    assert_eq!(full["impact"]["pickup_candidate_count"], 1);
    env.add_to_triage(&mut a, PROJECT, TRIAGE_A, TASK_A2).await;
    env.claim_ticket(&mut b, PROJECT, TASK_A2, json!([]), json!([]))
        .await;
    for selected in [TASK_A1, TASK_A2] {
        input["impact_task_ids"] = json!([selected]);
        let result = env.ok(&mut a, METHOD, input.clone()).await;
        assert_eq!(result["impact"]["complete"], false);
        assert_eq!(result["impact"]["reason"], "member_limit");
        assert!(result["impact"].get("pickup_candidate_count").is_none());
        assert_eq!(result["suggested_groups"], json!([]));
    }
    input.as_object_mut().unwrap().remove("impact_task_ids");
    assert!(env.ok(&mut a, METHOD, input).await.get("impact").is_none());
}

async fn started_pair() -> (Pass33Env, Mcp, Mcp) {
    let (env, mut a, b) = Pass33Env::new_pair().await;
    env.ok(
        &mut a,
        "triage_orchestrate",
        json!({"project_id":PROJECT,"action":"start",
        "triage_id":TRIAGE_A,"expected_revision":1}),
    )
    .await;
    (env, a, b)
}
