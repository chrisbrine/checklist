use super::{Credentials, Fixture, PROJECT, insert_task, success, workflow};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) async fn batch_completion_with_stale_sibling(
    fixture: &Fixture,
    caller: &Credentials,
    healthy: &str,
    healthy_attempt: &str,
    source: &Value,
) {
    let mut db = fixture.pool.begin().await.unwrap();
    let stale = insert_task(&mut db).await;
    let (stale_attempt, batch, batch_digest, missing) =
        seed_batch(&mut db, &stale, healthy_attempt, source).await;
    for (ordinal, (task, attempt, source)) in [
        (healthy, healthy_attempt, source),
        (&stale, &stale_attempt, &missing),
    ]
    .into_iter()
    .enumerate()
    {
        seed_member(
            &mut db,
            &batch,
            batch_digest,
            ordinal,
            task,
            (attempt, source),
        )
        .await;
    }
    db.commit().await.unwrap();
    let mut cursors = serde_json::Map::new();
    for task in [healthy, &stale] {
        let context = fixture
            .service
            .workflow_read(
                &caller.access_token,
                Some(PROJECT),
                "task_context",
                &json!({"task_id":task}),
            )
            .await
            .unwrap();
        assert!(context["direction_cursor"].is_string(), "{context}");
        cursors.insert(task.into(), context["direction_cursor"].clone());
    }
    let receipt = success(
        workflow(
            fixture,
            caller,
            "batch_complete_passing",
            json!({"batch_id":batch,"expected_revision":1,"expected_direction_cursors":cursors}),
        )
        .await,
    );
    assert_eq!(receipt["completed_task_ids"], json!([healthy]), "{receipt}");
    let blockers = receipt["blockers"].as_array().unwrap();
    assert_eq!(blockers.len(), 1);
    assert_eq!(blockers[0]["task_id"], stale);
    assert_eq!(blockers[0]["code"], "EVIDENCE_STALE");
}

async fn seed_batch(
    db: &mut PgConnection,
    stale: &str,
    healthy_attempt: &str,
    source: &Value,
) -> (String, String, Digest, Value) {
    let stale_attempt = Uuid::new_v4().to_string();
    let stale_capture = Uuid::new_v4().to_string();
    let batch = Uuid::new_v4().to_string();
    let triage = Uuid::new_v4().to_string();
    let batch_digest = Digest::hash(b"synthetic retained review batch");
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES($1,$2,$2,1,'Source hold completion')",
    )
    .bind(PROJECT)
    .bind(&triage)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.batches(project_id,id,revision,triage_id,phase,policy_revision,triage_revision,digest,details)
         VALUES($1,$2,1,$3,'review',1,1,$4,'{}')",
    ).bind(PROJECT).bind(&batch).bind(&triage).bind(batch_digest.as_bytes())
      .execute(&mut *db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state)
         VALUES($1,$2,1,$3,'implementation','submitted')",
    )
    .bind(PROJECT)
    .bind(&stale_attempt)
    .bind(stale)
    .execute(&mut *db)
    .await
    .unwrap();
    let mut missing = source.clone();
    missing["capture_id"] = json!(stale_capture);
    missing["archive_attachment_id"] = json!("missing-source-attachment");
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,parent_id,state,details)
         VALUES($1,$2,$3,'source_capture',1,$4,'verified',$5)",
    ).bind(&stale_capture).bind(PROJECT).bind(stale).bind(&stale_attempt).bind(&missing)
      .execute(&mut *db).await.unwrap();
    sqlx::query("UPDATE checklist.attempts SET state='submitted' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(healthy_attempt)
        .execute(&mut *db)
        .await
        .unwrap();

    (stale_attempt, batch, batch_digest, missing)
}

async fn seed_member(
    db: &mut PgConnection,
    batch: &str,
    batch_digest: Digest,
    ordinal: usize,
    task: &str,
    evidence: (&str, &Value),
) {
    let (attempt, source) = evidence;
    let manifest = Uuid::new_v4().to_string();
    let evidence = json!({"kind":"source","source_capture":source,
        "artifact_refs":[],"acceptance_evidence":[]});
    let digest = Digest::canonical(&evidence).unwrap();
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,created_at,details)
         VALUES($1,$2,1,$3,$4,$5,1,clock_timestamp(),$6)",
    ).bind(PROJECT).bind(&manifest).bind(task).bind(attempt)
      .bind(digest.as_bytes()).bind(json!({"evidence":evidence,"required_gates":[]}))
      .execute(&mut *db).await.unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET status_id='review',current_manifest_id=$3,active_attempt_id=NULL,revision=revision+1
         WHERE project_id=$1 AND id=$2",
    ).bind(PROJECT).bind(task).bind(&manifest).execute(&mut *db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.batch_members(project_id,batch_id,ordinal,task_id,snapshot)
         VALUES($1,$2,$3,$4,$5)",
    )
    .bind(PROJECT)
    .bind(batch)
    .bind(ordinal as i32)
    .bind(task)
    .bind(json!({"task_id":task,"target_manifest_id":manifest}))
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state,details)
         VALUES($1,$2,1,$3,'review','completed',$4)",
    )
    .bind(PROJECT)
    .bind(Uuid::new_v4().to_string())
    .bind(task)
    .bind(json!({"batch_id":batch,"batch_digest":batch_digest}))
    .execute(&mut *db)
    .await
    .unwrap();
}
