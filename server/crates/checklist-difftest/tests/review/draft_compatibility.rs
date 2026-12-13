use super::*;

pub(crate) async fn legacy_playtest_draft() {
    let case = Case::new().await;
    let task = case.task("Playtest with a saved draft").await;
    orchestrate_draft(&case, &task).await;
    let (review, _) = playtest_review(&case, &task).await;
    let mut pass = case.pass_input(&review, 1).await;
    let draft = case
        .command(1, "review_draft_save", pass.clone())
        .await
        .unwrap();
    pass["review_assessment"]["acceptance"][0]["result"] = json!("not_applicable");
    assert_eq!(
        denied(case.command(1, "review_draft_save", pass).await),
        "REVIEW_ASSESSMENT_INCOMPLETE"
    );

    restore_legacy_judgment(&case, &review).await;
    let result = publish_draft(&case, &draft).await;
    assert_eq!(
        result["review_assessment"]["acceptance"][0]["result"],
        "not_applicable"
    );
    assert_eq!(result["actor"], case.agents[1].issuer_id);
    assert_eq!(case.status(&task).await, "done");
}

pub(crate) async fn review_draft_with_reason() {
    let case = Case::new().await;
    let task = case.task("Draft with reason").await;
    let claim = decision_draft_review(&case, &task).await;
    let mut pass = case.pass_input(&claim, 1).await;
    pass["reason"] = json!("Reviewed the recorded decision.");
    let draft = case
        .command(1, "review_draft_save", pass.clone())
        .await
        .unwrap();
    assert_eq!(draft["draft_verdict"], "pass");
    assert_eq!(case.status(&task).await, "review");
    let result = publish_draft(&case, &draft).await;
    assert_eq!(result["reason"], pass["reason"]);
    assert_eq!(result["actor"], case.agents[1].issuer_id);
    assert_eq!(case.status(&task).await, "done");
}

async fn decision_draft_review(case: &Case, task: &Value) -> Value {
    orchestrate_draft(case, task).await;
    let submission = case.submit(task, 0).await;
    case.review(&submission, 1).await
}

async fn restore_legacy_judgment(case: &Case, review: &Value) {
    // Before this upgrade the same draft could be saved with this judgment.
    sqlx::query(
        "UPDATE checklist.attempts
         SET details=jsonb_set(details,'{review_draft,params,review_assessment,acceptance,0,result}',
                               to_jsonb('not_applicable'::text))
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id(review))
    .execute(&case.fixture.pool)
    .await
    .unwrap();
}

async fn publish_draft(case: &Case, draft: &Value) -> Value {
    case.command(
        2,
        "review_draft_submit",
        json!({"attempt_id":id(draft),"expected_revision":draft["revision"]}),
    )
    .await
    .unwrap()
}

async fn orchestrate_draft(case: &Case, task: &Value) {
    let triage = case
        .orchestrate(
            2,
            json!({
                "action":"start","name":"Synthetic draft triage"
            }),
        )
        .await;
    case.change_membership(2, &triage, id(task), "add").await;
}
