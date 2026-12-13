use super::*;
use checklist_store_communication::messages;

/// A Human Request answer reaches its live requester once as a `requester`
/// copy. It is not saved for pickup, so a later handler gets no second copy.
pub(crate) async fn requester_answer() {
    let c = Case::new().await;
    let request = c
        .worker(
            OTHER,
            "human_request_create",
            json!({"task_id":FREE,
        "title":"Requester copy","questions":[{"id":"owner-choice","prompt":"Continue?"}]}),
        )
        .await
        .unwrap();
    let answered = c
        .owner(
            Some(PROJECT),
            "human_request_answer",
            json!({"request_id":id(&request),
        "expected_revision":request["revision"],"response":"answered",
        "answers":[{"question_id":"owner-choice","text":"Continue"}]}),
        )
        .await
        .unwrap();
    let message = &answered["message"];
    assert_eq!(c.copies(message), ["other"]);
    assert_eq!(message["deliveries"][0]["recipient_role"], "requester");
    assert!(
        message["pickup_pending"].is_null(),
        "a delivered answer is not saved for pickup"
    );
    check_pending_answer(&c, &request, message).await;
    check_request_answer_pickup(&c, id(message)).await;
}

async fn check_request_answer_pickup(c: &Case, answer: &str) {
    let mut db = c.fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
        VALUES($1,'answer-member',1,'triage',$2,clock_timestamp())")
        .bind(PROJECT).bind(FREE).execute(&mut *db).await.unwrap();
    let picked = messages::pickup(&mut db, PROJECT, None, Some("triage"), c.sid(ORCHESTRATOR))
        .await
        .unwrap()
        .outcome;
    db.commit().await.unwrap();
    let saved = picked["saved_notes_delivered"].as_array().unwrap();
    assert!(
        saved.iter().all(|copy| copy["message_id"] != answer),
        "no second copy at pickup"
    );
    let copies: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.deliveries WHERE project_id=$1 AND message_id=$2",
    )
    .bind(PROJECT)
    .bind(answer)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap();
    assert_eq!(copies, 1, "the requester got exactly one copy");
}

async fn check_pending_answer(c: &Case, request: &Value, message: &Value) {
    let identity = c.fixture.service.access_handle();
    let args = json!({"project_id":PROJECT});
    let result = json!({"isError":false,"structuredContent":{}});
    let observed = identity
        .with_pending_notes(&c.agents[OTHER].access_token, &args, result.clone(), true)
        .await;
    let notes = &observed["structuredContent"]["_checklist"]["pending_notes"];
    let items = notes["items"].as_array().unwrap();
    let [item] = items.as_slice() else {
        panic!("expected one answer reminder");
    };
    assert_eq!(item["human_request_id"], request["id"]);
    assert_eq!(item["human_response_id"], message["human_response_id"]);
    assert!(item["human_response_id"].is_string());
    assert_eq!(item["delivery_id"], message["deliveries"][0]["id"]);
    assert_eq!(item["message_id"], message["id"]);
    assert!(item.get("body").is_none());
    assert!(!observed.to_string().contains("Continue?"));
    let other = identity
        .with_pending_notes(&c.agents[HOLDER].access_token, &args, result, true)
        .await;
    assert!(other["structuredContent"]["_checklist"]["pending_notes"].is_null());
}
