use super::*;
use checklist_domain::identity::Digest;
use checklist_store_identity_service::assembly::attachment_sources::ApprovalAttachment;

const IMAGE: &str = "checked-image";

pub(crate) async fn signed_image_answers() {
    let c = Case::new().await;
    let digest = Digest::hash(b"Synthetic image inspection");
    sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256)
        VALUES($1,$2,1,$3,'image.png','managed','available',$4)")
        .bind(PROJECT).bind(IMAGE).bind(TASK).bind(digest.as_bytes())
        .execute(&c.fixture.pool).await.unwrap();

    let (request, mut args) = answer_target(&c, digest, "What did you see?").await;
    let target = format!("request:{}", request["form_identity"].as_str().unwrap());
    let mark = json!({"artifact_id":IMAGE,"sha256":digest,"target_manifest_id":target});
    args["inspected_images"] =
        json!([{"artifact_id":IMAGE,"sha256":digest,"target_manifest_id":"stale"}]);
    assert_eq!(
        send(&c, &args, digest).await.unwrap_err(),
        "REVIEW_TARGET_MISMATCH"
    );
    args["inspected_images"] = json!([mark]);
    let answer = send(&c, &args, digest).await.unwrap();
    assert_eq!(
        answer["responses"][0]["inspected_images"],
        args["inspected_images"]
    );

    let (_, modern) = answer_target(&c, digest, "Can you confirm the image is current?").await;
    let answer = send(&c, &modern, digest).await.unwrap();
    assert_eq!(answer["state"], "answered");
    assert_eq!(answer["responses"][0]["inspected_images"], json!([]));
}

async fn answer_target(c: &Case, digest: Digest, prompt: &str) -> (Value, Value) {
    let request = c.worker(OTHER, "human_request_create", json!({
                "task_id":TASK,"title":prompt,"blocking":false,"target_attachment_id":IMAGE,
        "questions":[{"id":"observed","prompt":prompt}]
    })).await.unwrap();
    let args = json!({"request_id":request["id"],"expected_revision":request["revision"],
        "target_sha256":digest,"answers":[{"question_id":"observed","text":"Image reviewed"}]});
    (request, args)
}

async fn send(c: &Case, args: &Value, digest: Digest) -> Result<Value, String> {
    let method = "human_request_answer";
    let inspected = ApprovalAttachment {
        project: PROJECT.into(),
        task: TASK.into(),
        attachment: IMAGE.into(),
        bucket: "fixture".into(),
        key: "checked-image".into(),
        size: 26,
        digest: digest.as_bytes().to_vec(),
    };
    let signed = sign_command(&c.fixture, method, Some(PROJECT), args).await;
    let result = c
        .fixture
        .service
        .submit_owner_communication(
            &c.fixture.owner.access_token,
            signed.command(method, Some(PROJECT), args),
            c.fixture.store.clone(),
            Some(inspected),
        )
        .await;
    unpack(&c.fixture.pool, result).await
}
