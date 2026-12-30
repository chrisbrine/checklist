use crate::{
    harness::{Harness, Pending},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use checklist_store_media_service::media_decisions::{DeletionProgress, PreparedDeletion};
use checklist_store_runtime::base::fixture::admission;
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "capture_handoff.rs"]
mod handoff;

pub(crate) async fn check(h: &Harness) {
    exclusive_capture_and_finalized_files(h).await;
    handoff::borrowed_handoff(h).await;
    waits_for_import_recovery(h).await;
}

async fn exclusive_capture_and_finalized_files(h: &Harness) {
    let round = h.canceled_round("Capture inventory", "Capture fixture").await;
    let round_id = round["id"].as_str().unwrap();
    capture_owner(h, round_id, "capture-owned-intake", "capture-owned-anchor").await;
    let db = &h.fixture.pool;
    store_detached_capture_payload(db).await;
    let (attached_object, finalized_object, staging_object) = seed_capture_files(h, round_id).await;
    let attachment_id = attached_object.to_string();
    let reply = delete_across_capture_boundary(h, &round, &attachment_id).await;
    let data = &reply["data"];
    assert_owned_capture_removed(db, data, &attachment_id).await;
    assert_capture_file_receipts(db, data, attached_object, finalized_object, staging_object).await;
}

async fn delete_across_capture_boundary(h: &Harness, round: &Value, attachment: &str) -> Value {
    let args = json!({"round_id":round["id"],"expected_revision":round["revision"],
                      "reason":"Delete capture fixture across an interruption"});
    let mut interrupted = false;
    for attempt in 0..2 {
        if let Some(r) = run_capture_deletion_attempt(h, &args, attempt, &mut interrupted, attachment).await { return r; }
    }
    panic!("capture deletion did not finish");
}

async fn run_capture_deletion_attempt(h: &Harness, args: &Value, attempt: usize, interrupted: &mut bool, attachment: &str) -> Option<Value> {
    let (signed, _, pending) = h.start_owner_deletion(args).await;
    let mut prepared = pending.prepare_deletion(h).await;
    for pass in 0..50 {
        let progress = pending.advance_deletion(h, &mut prepared).await.unwrap();
        check_capture_boundary_step(h, attempt == 1 && pass == 0, &progress, attachment).await;
        if progress == DeletionProgress::Finished {
            assert!(*interrupted, "deletion bypassed the capture boundary");
            assert_capture_history(h, attachment).await;
            return Some(h.deletion_receipt(args, &signed).await.unwrap());
        }
        assert_eq!(progress, DeletionProgress::Committed);
        if interrupt_at_capture_boundary(h, interrupted, attachment).await { break; }
    }
    None
}

const SETTLED: &str = "storage_managed_file_loss_settled";

async fn seed_capture_history(h: &Harness, attachment: &str) {
    sqlx::query(
        "WITH clock AS (
            UPDATE checklist.installation SET event_head=event_head+8
            RETURNING event_head-8 AS start, statement_timestamp() AS at
         ), fixture(n,id,project,entity,entity_kind,kind) AS (VALUES
             (1,'capture-history-legacy',$1,$3,NULL,$4),
             (2,'capture-history-typed',$1,$3,'attachment',$4),
             (3,'capture-history-other',$1,'other-attachment','attachment',$4),
             (4,'capture-history-foreign',$2,$3,'attachment',$4),
             (5,'capture-history-collision',$1,$3,'object',$4),
             (6,'capture-history-payload',$1,NULL,NULL,'media_fixture'),
             (7,'capture-history-nonmedia-payload',$1,NULL,NULL,$4),
             (8,'capture-history-prefix',$1,NULL,NULL,'mediafixture')
         ), keys AS (
             INSERT INTO checklist.event_ids(id,seq,occurred_at)
             SELECT id,start+n,at FROM fixture CROSS JOIN clock RETURNING *
         )
         INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,entity_kind,visibility,payload)
         SELECT keys.id,seq,occurred_at,project,entity,'fixture',kind,entity_kind,'project',
                CASE WHEN entity IS NULL THEN jsonb_build_object('attachment_id',$3::text)
                     ELSE jsonb_build_object('path','Capture/missing-preview.jpg') END
         FROM keys JOIN fixture USING(id)",
    )
    .bind(PROJECT)
    .bind(OTHER_PROJECT)
    .bind(attachment)
    .bind(SETTLED)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}

#[derive(sqlx::FromRow)]
struct Event {
    id: String,
    kind: String,
    entity_id: Option<String>,
    entity_kind: Option<String>,
    visibility: String,
    payload: Value,
}

async fn assert_capture_history(h: &Harness, attachment: &str) {
    let rows: Vec<Event> = sqlx::query_as(
        "SELECT id::text,kind,entity_id::text,entity_kind,visibility,payload::jsonb
         FROM checklist.events WHERE id LIKE 'capture-history-%' ORDER BY id",
    )
    .fetch_all(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 8);
    for event in rows {
        let expected = capture_event_expectation(&event.id, attachment);
        assert_eq!(
            (
                event.kind.as_str(),
                event.entity_id.as_deref(),
                event.entity_kind.as_deref(),
                event.visibility.as_str(),
                event.payload
            ),
            expected,
            "{}",
            event.id
        );
    }
}

async fn waits_for_import_recovery(h: &Harness) {
    let round = h
        .canceled_round("Recoverable capture", "Capture fixture")
        .await;
    let id = round["id"].as_str().unwrap();
    seed_recovery_import(h, id).await;
    let db = &h.fixture.pool;
    let args =
        json!({"round_id":id,"expected_revision":round["revision"],"reason":"Import recovery"});
    let (signed, accepted, run) = h.start_owner_deletion(&args).await;
    let mut prepared = run.prepare_deletion(h).await;
    assert_import_wait(h, &run, &mut prepared).await;
    assert_import_receipt(h, &args, &signed, &accepted, false).await;
    settle_recovery_import(db).await;
    assert_import_cleanup_finished(h, &run, &mut prepared).await;
    assert_import_receipt(h, &args, &signed, &accepted, true).await;
}

pub(super) async fn delete(h: &Harness, round: &Value) -> Result<Value, String> {
    let args = json!({"round_id":round["id"],"expected_revision":round["revision"],"reason":"Delete capture fixture"});
    let (signed, _, pending) = h.start_owner_deletion(&args).await;
    let prepared = pending.prepare_deletion(h).await;
    assert_eq!(
        pending.finish_deletion(h, prepared).await.unwrap(),
        DeletionProgress::Finished
    );
    h.deletion_receipt(&args, &signed).await
}

pub(super) async fn capture_owner(h: &Harness, round: &str, intake_id: &str, owner_id: &str) {
    let db = &h.fixture.pool;
    sqlx::query("INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details)
        VALUES($1,$2,1,'media_attachment_owner','active',jsonb_build_object('owner_kind','media_intake','owner_id',$3::text))")
        .bind(owner_id).bind(PROJECT).bind(intake_id).execute(db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
        VALUES($1,$2,1,'media_intake',$3,jsonb_build_object('attachment_owner_id',$4::text))",
    )
    .bind(intake_id)
    .bind(PROJECT)
    .bind(round)
    .bind(owner_id)
    .execute(db)
    .await
    .unwrap();
}

pub(super) async fn import_job(
    h: &Harness,
    id: &str,
    owner_id: &str,
    attachment_id: &str,
    state: &str,
    objects: Value,
) {
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details)
        VALUES($1,$2,1,'attachment_import',$3,jsonb_build_object('attachment_owner_id',$4::text,
            'attachment_owner_kind','media_intake','attachment_id',$5::text,'objects',$6::jsonb))",
    )
    .bind(id)
    .bind(PROJECT)
    .bind(state)
    .bind(owner_id)
    .bind(attachment_id)
    .bind(objects)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}

pub(super) async fn attachment(h: &Harness, id: &str, task: Option<&str>, details: Value) {
    sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,details)
        VALUES($1,$2,1,$3,'Captured original','managed','available',$4)")
        .bind(PROJECT).bind(id).bind(task).bind(details).execute(&h.fixture.pool).await.unwrap();
}

pub(super) async fn managed_object(h: &Harness, name: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
        bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
        VALUES($1,$1,$2,'media',1,1,'fixture',$3,$3,14,sha256('fixture bytes'::bytea),'available',
            clock_timestamp(),clock_timestamp())",
    )
    .bind(id)
    .bind(PROJECT)
    .bind(name)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    id
}

async fn store_detached_capture_payload(db: &sqlx::PgPool) {
    let payload = Uuid::new_v4();
    sqlx::query(
        "WITH fixture AS (
         SELECT convert_to(jsonb_build_object('attachment_owner_id','capture-owned-anchor',
            'padding',repeat('x',140000))::text,'UTF8') AS body
      ), saved AS (
         INSERT INTO checklist.payloads(id,bytes,sha256,part_count)
            SELECT $1,octet_length(body),sha256(body),1 FROM fixture RETURNING id
      ) INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
        SELECT id,0,body FROM saved CROSS JOIN fixture",
    )
    .bind(payload)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.media_records SET payload_id=$1,details='{}' WHERE id='capture-owned-intake'")
        .bind(payload).execute(db).await.unwrap();
}

async fn seed_capture_files(h: &Harness, round_id: &str) -> (Uuid, Uuid, Uuid) {
    let db = &h.fixture.pool;
    let attached_object = managed_object(h, "capture-original").await;
    let finalized_object = managed_object(h, "unattached-final").await;
    let staging_object = managed_object(h, "unattached-staging").await;
    let attachment_id = attached_object.to_string();
    import_job(
        h,
        "capture-owned-import",
        "capture-owned-anchor",
        &attachment_id,
        "settled",
        json!([]),
    )
    .await;
    import_job(
        h,
        "capture-unattached-import",
        "capture-owned-anchor",
        &Uuid::new_v4().to_string(),
        "finalized",
        json!([
            {"object_id":finalized_object,"representation":"original"},
            {"object_id":staging_object,"representation":"staging_preview"}
        ]),
    )
    .await;
    attachment(
        h,
        &attachment_id,
        None,
        json!({
            "attachment_owner_id":"capture-owned-anchor","attachment_owner_kind":"media_intake",
            "storage_job_id":"capture-owned-import","object_id":attached_object
        }),
    )
    .await;
    sqlx::query("INSERT INTO checklist.storage_holds(id,project_id,revision,attachment_id,owner_reference_id,
        object_id,kind,state) VALUES('capture-owned-hold',$1,1,$2,'capture-owned-anchor',$3,'media_reference','released')")
        .bind(PROJECT).bind(&attachment_id).bind(attached_object).execute(db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
         SELECT 'capture-owned-link-'||n,$1,1,'media_intake_row',$2,
           jsonb_build_object('intake_id','capture-owned-intake',
               'storage_job_id','capture-unattached-import')
         FROM generate_series(1,70) n",
    )
    .bind(PROJECT)
    .bind(round_id)
    .execute(db)
    .await
    .unwrap();

    (attached_object, finalized_object, staging_object)
}

async fn assert_capture_file_receipts(
    db: &sqlx::PgPool,
    data: &Value,
    attached_object: Uuid,
    finalized_object: Uuid,
    staging_object: Uuid,
) {
    let files: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT object_id,reason FROM checklist.storage_job_items
        WHERE job_id=$1 AND section='files' ORDER BY ordinal",
    )
    .bind(data["byte_deletion_receipt_id"].as_str().unwrap())
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(files.len(), 3);
    assert!(files.contains(&(attached_object, "backup_required".into())));
    assert!(files.contains(&(finalized_object, "backup_required".into())));
    assert!(files.contains(&(staging_object, "staging_requires_import_recovery".into())));
}

async fn assert_no_dangling_capture_edges(h: &Harness) {
    // This read runs after the transaction committed. It covers
    // inline edges, a detached intake payload, and an internal edge.
    let dangling: Vec<(String, String)> = sqlx::query_as(
                "SELECT m.id::text,edge.target FROM checklist.media_records m
                 CROSS JOIN LATERAL (
                    SELECT COALESCE(checklist.retention_receipt_payload(m.payload_id),
                        m.details::jsonb) AS doc
                 ) body
                 CROSS JOIN LATERAL (VALUES (body.doc->>'attachment_owner_id',true),
                    (body.doc->>'storage_job_id',true),(body.doc->>'intake_id',false)) edge(target,job)
                 WHERE m.project_id=$1 AND m.id LIKE 'capture-owned-%' AND edge.target IS NOT NULL
                   AND NOT (CASE WHEN edge.job THEN EXISTS(
                        SELECT FROM checklist.storage_jobs j WHERE j.project_id=$1 AND j.id=edge.target)
                     ELSE EXISTS(SELECT FROM checklist.media_records t
                                 WHERE t.project_id=$1 AND t.id=edge.target) END)",
            )
            .bind(PROJECT)
            .fetch_all(&h.fixture.pool)
            .await
            .unwrap();
    assert!(
        dangling.is_empty(),
        "committed dangling media edges: {dangling:?}"
    );
}

async fn interrupt_at_capture_boundary(
    h: &Harness,
    interrupted: &mut bool,
    attachment: &str,
) -> bool {
    let boundary: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.storage_jobs WHERE id='capture-owned-anchor')
                  AND NOT EXISTS(SELECT FROM checklist.storage_jobs WHERE id='capture-owned-import')",
            )
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap();
    if !*interrupted && boundary {
        *interrupted = true;
        seed_capture_history(h, attachment).await;
        admission(&h.fixture.store)
            .restart_operations()
            .await
            .unwrap();
        return true;
    }
    false
}

fn capture_event_expectation<'a>(
    id: &str,
    attachment: &'a str,
) -> (
    &'static str,
    Option<&'a str>,
    Option<&'static str>,
    &'static str,
    Value,
) {
    let preview = json!({"path":"Capture/missing-preview.jpg"});
    let payload_only = json!({"attachment_id":attachment});
    match id {
        "capture-history-legacy" | "capture-history-typed" | "capture-history-payload" => {
            ("media_history_redacted", None, None, "purged", json!({}))
        }
        "capture-history-other" => (
            SETTLED,
            Some("other-attachment"),
            Some("attachment"),
            "project",
            preview,
        ),
        "capture-history-foreign" => (
            SETTLED,
            Some(attachment),
            Some("attachment"),
            "project",
            preview,
        ),
        "capture-history-collision" => (
            SETTLED,
            Some(attachment),
            Some("object"),
            "project",
            preview,
        ),
        "capture-history-nonmedia-payload" => (SETTLED, None, None, "project", payload_only),
        "capture-history-prefix" => ("mediafixture", None, None, "project", payload_only),
        id => panic!("unexpected event {id}"),
    }
}

async fn assert_import_wait(h: &Harness, run: &Pending, prepared: &mut PreparedDeletion) {
    let mut waiting = false;
    for _ in 0..20 {
        match run.advance_deletion(h, prepared).await.unwrap() {
            DeletionProgress::Committed => {}
            DeletionProgress::Waiting("media_import_recovery") => {
                waiting = true;
                break;
            }
            progress => panic!("expected import wait, got {progress:?}"),
        }
    }
    assert!(waiting);
}

async fn settle_recovery_import(db: &sqlx::PgPool) {
    let mut recovery = db.begin().await.unwrap();
    sqlx::query(
        "UPDATE checklist.storage_jobs SET state='settled' WHERE id='capture-recovery-import'",
    )
    .execute(&mut *recovery)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.commands SET protected_refcount=0
         WHERE principal='fixture:import' AND command_id='capture-recovery-command'",
    )
    .execute(&mut *recovery)
    .await
    .unwrap();
    recovery.commit().await.unwrap();
}

async fn assert_import_cleanup_finished(
    h: &Harness,
    run: &Pending,
    prepared: &mut PreparedDeletion,
) {
    let mut finished = false;
    for _ in 0..30 {
        match run.advance_deletion(h, prepared).await.unwrap() {
            DeletionProgress::Committed => {}
            DeletionProgress::Finished => {
                finished = true;
                break;
            }
            progress => panic!("expected deletion continuation, got {progress:?}"),
        }
    }
    assert!(finished);
}

async fn assert_owned_capture_removed(db: &sqlx::PgPool, data: &Value, attachment_id: &str) {
    assert_eq!(data["counts"]["storage_job"], 3);
    assert_eq!(data["counts"]["storage_hold"], 1);
    assert_eq!(data["counts"]["attachment"], 1);
    assert_eq!(data["kept_attachments"], json!([]));
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM checklist.storage_jobs
        WHERE id IN ('capture-owned-anchor','capture-owned-import','capture-unattached-import'))"
        )
        .fetch_one(db)
        .await
        .unwrap()
    );
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM checklist.storage_holds WHERE id='capture-owned-hold')"
        )
        .fetch_one(db)
        .await
        .unwrap()
    );
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM checklist.attachments WHERE project_id=$1 AND id=$2)"
        )
        .bind(PROJECT)
        .bind(attachment_id)
        .fetch_one(db)
        .await
        .unwrap()
    );
}

async fn check_capture_boundary_step(
    h: &Harness,
    resumed: bool,
    progress: &DeletionProgress,
    attachment: &str,
) {
    if resumed {
        assert_eq!(*progress, DeletionProgress::Committed);
        assert_capture_history(h, attachment).await;
    }
    assert_no_dangling_capture_edges(h).await;
}

async fn seed_recovery_import(h: &Harness, id: &str) {
    capture_owner(h, id, "capture-recovery-intake", "capture-recovery-anchor").await;
    import_job(
        h,
        "capture-recovery-import",
        "capture-recovery-anchor",
        "capture-recovery-no-attachment",
        "repair_required",
        json!([]),
    )
    .await;
    let db = &h.fixture.pool;
    sqlx::query("INSERT INTO checklist.commands
          (principal,command_id,project_id,method,digest,state,semantic_committed,protected_refcount,result)
        VALUES('fixture:import','capture-recovery-command',$1,'attachment_add',sha256('proof'::bytea),
          'succeeded',true,1,jsonb_build_object('job_id','capture-recovery-import'))")
        .bind(PROJECT).execute(db).await.unwrap();
    sqlx::query(
        "UPDATE checklist.storage_jobs SET parent_principal='fixture:import',
           parent_command_id='capture-recovery-command' WHERE id='capture-recovery-import'",
    )
    .execute(db)
    .await
    .unwrap();
}

async fn assert_import_receipt(
    h: &Harness,
    args: &Value,
    signed: &crate::identity_fixture::Signed,
    accepted: &Value,
    completed: bool,
) {
    let receipt = h.deletion_receipt(args, signed).await.unwrap();
    assert_eq!(receipt["operation_id"], accepted["operation_id"]);
    let expected = if completed {
        assert_eq!(receipt["data"]["counts"]["storage_job"], 2);
        "expired"
    } else {
        assert_eq!(receipt["data"]["state"], "running");
        assert_eq!(receipt["data"]["waiting_reason"], "media_import_recovery");
        "succeeded"
    };
    let state: String = sqlx::query_scalar(
        "SELECT state FROM checklist.commands WHERE principal='fixture:import' AND command_id='capture-recovery-command'",
    ).fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(state, expected);
}
