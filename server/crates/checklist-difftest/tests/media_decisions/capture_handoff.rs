use super::{
    Harness, PROJECT, Value, attachment, capture_owner, delete, import_job, json, managed_object,
};

pub(super) async fn borrowed_handoff(h: &Harness) {
    let predecessor = h
        .canceled_round("Borrowed capture predecessor", "Capture fixture")
        .await;
    let successor = h
        .canceled_round("Borrowed capture successor", "Capture fixture")
        .await;
    let (id, preserved) = seed_borrowed_capture(h, &predecessor, &successor).await;
    assert_borrowed_capture_retirement(h, &predecessor, &successor, &id, preserved).await;
}

async fn seed_borrowed_capture(
    h: &Harness,
    predecessor: &Value,
    successor: &Value,
) -> (String, Value) {
    let predecessor_id = predecessor["id"].as_str().unwrap();
    let successor_id = successor["id"].as_str().unwrap();
    capture_owner(
        h,
        predecessor_id,
        "capture-predecessor-intake",
        "capture-predecessor-anchor",
    )
    .await;
    seed_handoff_ticket(&h.fixture.pool).await;
    let db = &h.fixture.pool;
    let task = HANDOFF_TASK;
    let original = managed_object(h, "borrowed-original").await;
    let id = original.to_string();
    let mut preserved = json!({
        "attachment_owner_id":"capture-predecessor-anchor","attachment_owner_kind":"media_intake",
        "storage_job_id":"capture-predecessor-import","object_id":original,
        "media_capture_history":{"format":1,"state":"round_deleted","round_id":"historic-capture-round",
            "owner_id":"historic-anchor","owner_kind":"media_intake","import_job_id":"historic-import"},
        "ticket_annotation":"Keep the captured provenance"
    });
    import_job(
        h,
        "capture-predecessor-import",
        "capture-predecessor-anchor",
        &id,
        "committed",
        json!([]),
    )
    .await;
    preserved["media_cleanup_round_id"] = json!(successor_id);
    attachment(h, &id, Some(task), preserved.clone()).await;
    sqlx::query("UPDATE checklist.media_records SET details=details || jsonb_build_object('predecessor_round_id',$2::text)
        WHERE id=$1").bind(successor_id).bind(predecessor_id).execute(db).await.unwrap();

    (id, preserved)
}

const HANDOFF_TASK: &str = "capture-handoff-task";

async fn assert_borrowed_capture_retirement(
    h: &Harness,
    predecessor: &Value,
    successor: &Value,
    id: &str,
    preserved: Value,
) {
    let db = &h.fixture.pool;
    let successor_id = successor["id"].as_str().unwrap();
    let task = HANDOFF_TASK;
    assert_eq!(
        delete(h, successor).await.unwrap_err(),
        "MEDIA_ROUND_REFERENCED"
    );
    let (revision, details) = retained_attachment(db, id).await;
    assert_eq!((revision, details), (1, preserved.clone()));

    sqlx::query("UPDATE checklist.media_records SET details=details || jsonb_build_object('done_task_cleanup',$2::jsonb)
        WHERE id=$1").bind(successor_id)
        .bind(json!({"state":"handed_off","task_id":task,"attachment_ids":[id]}))
        .execute(db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.human_requests
         (project_id,id,revision,task_id,requester_kind,requester_label,form_revision,blocking,
          state,created_at,updated_at,form)
       VALUES($1,'capture-owner-request',1,$2,'system','Fixture',1,true,
          'pending',clock_timestamp(),clock_timestamp(),'{}')",
    )
    .bind(PROJECT)
    .bind(task)
    .execute(db)
    .await
    .unwrap();
    assert_eq!(
        delete(h, successor).await.unwrap_err(),
        "MEDIA_OWNER_REQUEST_PENDING"
    );
    sqlx::query("UPDATE checklist.human_requests SET state='answered' WHERE project_id=$1 AND id='capture-owner-request'")
        .bind(PROJECT).execute(db).await.unwrap();
    assert_completed_handoff(h, predecessor, successor, id, preserved).await;
}

async fn seed_handoff_ticket(db: &sqlx::PgPool) {
    let task = HANDOFF_TASK;
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'capture-done-status',1,'Done','done',10)",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'capture-epic','CAP',1,'Captures')",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,title,epic_id,status_id,readiness)
        VALUES($1,$2,'CAP-1',1,'Capture handoff','capture-epic','capture-done-status','ready')")
        .bind(PROJECT).bind(task).execute(db).await.unwrap();
}

async fn assert_completed_handoff(
    h: &Harness,
    predecessor: &Value,
    successor: &Value,
    id: &str,
    mut preserved: Value,
) {
    let db = &h.fixture.pool;
    let task = HANDOFF_TASK;
    let reply = delete(h, successor).await.unwrap();
    assert_eq!(
        reply["data"]["kept_attachments"],
        json!([{
            "attachment_id":id,"task_id":task,"task_key":"CAP-1","status":"kept","reason":"kept_with_ticket"
        }])
    );
    assert_eq!(reply["data"]["files"], json!([]));
    let (revision, details) = retained_attachment(db, id).await;
    preserved
        .as_object_mut()
        .unwrap()
        .remove("media_cleanup_round_id");
    assert_eq!((revision, details), (2, preserved));
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT state FROM checklist.storage_jobs WHERE id='capture-predecessor-import'"
        )
        .fetch_one(db)
        .await
        .unwrap(),
        "committed"
    );
    assert_eq!(
        h.header(&predecessor["id"], false).await["state"],
        "canceled"
    );
}

async fn retained_attachment(db: &sqlx::PgPool, id: &str) -> (i64, Value) {
    sqlx::query_as(
        "SELECT revision::bigint,details::jsonb
        FROM checklist.attachments WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id)
    .fetch_one(db)
    .await
    .unwrap()
}
