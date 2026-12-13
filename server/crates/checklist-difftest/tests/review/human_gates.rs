use super::*;
use checklist_store_identity::owner::VerifiedOwner;

const REQUEST: &str = "review-human-request";
const RESPONSE: &str = "review-human-response";

pub(crate) async fn gates() -> Value {
    let case = Case::new().await;
    sqlx::query("UPDATE checklist.projects SET details=jsonb_build_object('policy',jsonb_build_object('required_gates',jsonb_build_array('review','human_approval'))) WHERE id=$1")
        .bind(PROJECT).execute(&case.fixture.pool).await.unwrap();
    let task = case.task("Two required gates").await;
    let attempt = case.claim(&task, 0).await;
    let sha = Digest::hash(b"Synthetic immutable candidate");
    let artifact = "synthetic-candidate";
    install_gate_artifact(&case, &task, artifact, &sha, "text/plain").await;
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

#[tokio::test]
async fn multi_image_approval_accepts_bound_proof_and_checks_explicit_coverage() {
    let case = Case::new().await;
    sqlx::query(
        "UPDATE checklist.projects SET details=jsonb_build_object('policy',
        jsonb_build_object('required_gates',jsonb_build_array('human_approval'))) WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let task = case.task("Two images for owner approval").await;
    let attempt = case.claim(&task, 0).await;
    let first = Digest::hash(b"First exact image");
    let second = Digest::hash(b"Second exact image");
    install_gate_artifact(&case, &task, "first", &first, "image/png").await;
    install_gate_artifact(&case, &task, "second", &second, "image/jpeg").await;
    let submitted = case
        .submit_evidence(
            &attempt,
            0,
            json!({"kind":"artifact","artifact_refs":[
                {"artifact_id":"first","sha256":first},{"artifact_id":"second","sha256":second}
            ]}),
        )
        .await
        .unwrap();
    let selector = case.selector(&submitted, "human_approval").await;
    bind_human_gate_request(&case, &task, &submitted, &selector, "first", &first).await;
    let partial = json!([{"artifact_id":"first","sha256":first,
        "target_manifest_id":submitted["manifest_id"]}]);
    let refused = record_human_answer(&case, &first, Some(partial)).await;
    assert!(matches!(
        refused,
        Err(checklist_store_core::AuthError::Store(Error::Conflict))
    ));
    assert_eq!(case.status(&task).await, "review");
    let passed = record_human_answer(&case, &first, None).await.unwrap();
    assert_eq!(receipt_body(passed)["completion"]["completed"], true);
    assert_eq!(case.status(&task).await, "done");
    let marks: Value = sqlx::query_scalar(
        "SELECT details->'inspected_images' FROM checklist.reviews
         WHERE project_id=$1 AND task_id=$2 AND gate='human_approval'",
    )
    .bind(PROJECT)
    .bind(id(&task))
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(marks, json!([]));
}

async fn assert_frozen_original(case: &Case, submitted: &Value, artifact: &str, sha: &Digest) {
    let frozen = manifest(case, submitted).await;
    let original = &frozen["inspection_snapshots"][0];
    assert_eq!(original["attachment_id"], artifact);
    assert_eq!(original["attachment_revision"], 1);
    assert_eq!(original["object_version"], 1);
    assert_eq!(original["sha256"], json!(sha));
}

pub(crate) async fn install_gate_artifact(
    case: &Case,
    task: &Value,
    artifact: &str,
    sha: &Digest,
    mime: &str,
) {
    let object = Uuid::new_v4();
    sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,details)
        VALUES ($1,$2,1,$3,$2,'candidate','managed','available',$4,29,$5)")
        .bind(PROJECT).bind(artifact).bind(id(task)).bind(sha.as_bytes()).bind(json!({"content_type":mime}))
        .execute(&case.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
        object_key,display_name,size,sha256,state,created_at,updated_at)
        VALUES($1,$1,$2,$3,'original',1,1,'fixture',$5,'candidate',29,$4,'available',
          statement_timestamp(),statement_timestamp())")
        .bind(object).bind(PROJECT).bind(id(task)).bind(sha.as_bytes()).bind(artifact)
        .execute(&case.fixture.pool).await.unwrap();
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
    let result = record_human_answer(case, sha, None).await.unwrap();
    assert_eq!(receipt_body(result)["completion"]["completed"], true);
}

async fn record_human_answer(
    case: &Case,
    sha: &Digest,
    marks: Option<Value>,
) -> Result<Receipt, checklist_store_core::AuthError> {
    let mut args = json!({"request_id":REQUEST,"target_sha256":sha,"answers":[{"question_id":"approve","result":"approved"}]});
    let partial = marks.is_some();
    if let Some(marks) = marks {
        args["inspected_images"] = marks;
    }
    let signed = sign_command(&case.fixture, "human_request_answer", Some(PROJECT), &args).await;
    case.fixture
        .service
        .submit_owner(
            &case.fixture.owner.access_token,
            signed.command("human_request_answer", Some(PROJECT), &args),
            |db, proof| Box::pin(apply_recorded_answer(db, proof, args.clone(), partial)),
        )
        .await
}

async fn apply_recorded_answer(
    db: &mut PgConnection,
    proof: VerifiedOwner,
    payload: Value,
    partial: bool,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    checklist_store_core::lock_project_work(db, PROJECT).await?;
    sqlx::query("INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,origin,
        proof_id,created_at,payload) VALUES($1,$2,$3,1,1,'owner_verified',$4,statement_timestamp(),$5)")
        .bind(PROJECT).bind(RESPONSE).bind(REQUEST).bind(proof.proof_id()).bind(payload).execute(&mut *db).await?;
    let result = review::apply_human_answer(db, PROJECT, REQUEST, RESPONSE, &proof).await;
    if partial {
        assert_eq!(
            denied(result.map(|work| work.outcome)),
            "IMAGE_INSPECTION_REQUIRED"
        );
        return Err(Error::Conflict);
    }
    Ok(persist(result.map_err(map_error)?))
}

async fn bind_human_gate_request(
    case: &Case,
    task: &Value,
    submitted: &Value,
    selector: &Value,
    artifact: &str,
    sha: &Digest,
) {
    let mut db = case.fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
          form_revision,target_attachment_id,target_manifest_id,target_digest,blocking,state,created_at,form)
        VALUES($1,$2,1,$3,'owner','fixture-owner',1,$4,$5,$6,true,'pending',statement_timestamp(),$7)")
        .bind(PROJECT).bind(REQUEST).bind(id(task)).bind(artifact).bind(submitted["manifest_id"].as_str())
        .bind(sha.as_bytes()).bind(json!({"questions":[{"id":"approve","type":"approval"}]}))
        .execute(&mut *db).await.unwrap();
    checklist_store_core::lock_project_work(&mut db, PROJECT)
        .await
        .unwrap();
    review::bind_human_gate(
        &mut db,
        PROJECT,
        REQUEST,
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
