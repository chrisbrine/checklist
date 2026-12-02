use crate::{
    harness::{Harness, Permit, scope},
    identity_fixture::{OTHER_PROJECT, PROJECT, sign_command},
};
use checklist_store::{
    media_authoring::Method as A,
    media_decisions::{DeletionProgress, Method as M},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub async fn check(h: &Harness) {
    exclusive_capture_and_finalized_files(h).await;
    borrowed_handoff(h).await;
    waits_for_import_recovery(h).await;
}

async fn exclusive_capture_and_finalized_files(h: &Harness) {
    let round = canceled_round(h, "Capture inventory").await;
    let round_id = round["id"].as_str().unwrap();
    capture_owner(h, round_id, "capture-owned-intake", "capture-owned-anchor").await;
    let db = &h.fixture.pool;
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

    let reply = delete_across_capture_boundary(h, &round, &attachment_id).await;
    let data = &reply["data"];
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
        .bind(&attachment_id)
        .fetch_one(db)
        .await
        .unwrap()
    );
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

async fn delete_across_capture_boundary(h: &Harness, round: &Value, attachment: &str) -> Value {
    let args = json!({"round_id":round["id"],"expected_revision":round["revision"],
                      "reason":"Delete capture fixture across an interruption"});
    let mut interrupted = false;
    for attempt in 0..2 {
        let signed = sign_command(&h.fixture, M::RoundDelete.name(), Some(PROJECT), &args).await;
        let accepted = h.signed_http(M::RoundDelete, &args, &signed).await.unwrap();
        let pending = h
            .start(
                serde_json::from_value(accepted["operation_id"].clone()).unwrap(),
                false,
            )
            .await;
        let mut prepared = h
            .service
            .prepare_deletion(pending.caller(), scope(), &pending.run)
            .await
            .unwrap();
        for pass in 0..50 {
            let progress = h
                .service
                .advance_deletion(
                    pending.caller(),
                    scope(),
                    &pending.run,
                    &pending.lease,
                    &Permit,
                    &mut prepared,
                )
                .await
                .unwrap();
            if attempt == 1 && pass == 0 {
                assert_eq!(progress, DeletionProgress::Committed);
                assert_capture_history(h, attachment).await;
            }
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
            if progress == DeletionProgress::Finished {
                assert!(interrupted, "deletion bypassed the capture boundary");
                assert_capture_history(h, attachment).await;
                return h.signed_http(M::RoundDelete, &args, &signed).await.unwrap();
            }
            assert_eq!(progress, DeletionProgress::Committed);
            let capture_boundary: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.storage_jobs WHERE id='capture-owned-anchor')
                  AND NOT EXISTS(SELECT FROM checklist.storage_jobs WHERE id='capture-owned-import')",
            )
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap();
            if !interrupted && capture_boundary {
                interrupted = true;
                seed_capture_history(h, attachment).await;
                h.fixture.store.restart_operations().await.unwrap();
                break;
            }
        }
    }
    panic!("capture deletion did not finish");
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

async fn assert_capture_history(h: &Harness, attachment: &str) {
    #[derive(sqlx::FromRow)]
    struct Event {
        id: String,
        kind: String,
        entity_id: Option<String>,
        entity_kind: Option<String>,
        visibility: String,
        payload: Value,
    }
    let rows: Vec<Event> = sqlx::query_as(
        "SELECT id::text,kind,entity_id::text,entity_kind,visibility,payload::jsonb
         FROM checklist.events WHERE id LIKE 'capture-history-%' ORDER BY id",
    )
    .fetch_all(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 8);
    for event in rows {
        let preview = json!({"path":"Capture/missing-preview.jpg"});
        let payload_only = json!({"attachment_id":attachment});
        let expected = match event.id.as_str() {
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
        };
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

async fn borrowed_handoff(h: &Harness) {
    let predecessor = canceled_round(h, "Borrowed capture predecessor").await;
    let predecessor_id = predecessor["id"].as_str().unwrap();
    let successor = canceled_round(h, "Borrowed capture successor").await;
    let successor_id = successor["id"].as_str().unwrap();
    capture_owner(
        h,
        predecessor_id,
        "capture-predecessor-intake",
        "capture-predecessor-anchor",
    )
    .await;
    let db = &h.fixture.pool;
    let task = "capture-handoff-task";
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

    assert_eq!(
        delete(h, &successor).await.unwrap_err(),
        "MEDIA_ROUND_REFERENCED"
    );
    let (revision, details): (i64, Value) = sqlx::query_as(
        "SELECT revision::bigint,details::jsonb
        FROM checklist.attachments WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&id)
    .fetch_one(db)
    .await
    .unwrap();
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
        delete(h, &successor).await.unwrap_err(),
        "MEDIA_OWNER_REQUEST_PENDING"
    );
    sqlx::query("UPDATE checklist.human_requests SET state='answered' WHERE project_id=$1 AND id='capture-owner-request'")
        .bind(PROJECT).execute(db).await.unwrap();
    let reply = delete(h, &successor).await.unwrap();
    assert_eq!(
        reply["data"]["kept_attachments"],
        json!([{
            "attachment_id":id,"task_id":task,"task_key":"CAP-1","status":"kept","reason":"kept_with_ticket"
        }])
    );
    assert_eq!(reply["data"]["files"], json!([]));
    let (revision, details): (i64, Value) = sqlx::query_as(
        "SELECT revision::bigint,details::jsonb
        FROM checklist.attachments WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&id)
    .fetch_one(db)
    .await
    .unwrap();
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

async fn waits_for_import_recovery(h: &Harness) {
    let round = canceled_round(h, "Recoverable capture").await;
    let id = round["id"].as_str().unwrap();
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

    let args =
        json!({"round_id":id,"expected_revision":round["revision"],"reason":"Import recovery"});
    let signed = sign_command(&h.fixture, M::RoundDelete.name(), Some(PROJECT), &args).await;
    let accepted = h.signed_http(M::RoundDelete, &args, &signed).await.unwrap();
    let run = h
        .start(
            serde_json::from_value(accepted["operation_id"].clone()).unwrap(),
            false,
        )
        .await;
    let mut prepared = h
        .service
        .prepare_deletion(run.caller(), scope(), &run.run)
        .await
        .unwrap();
    let mut waiting = false;
    for _ in 0..20 {
        match h
            .service
            .advance_deletion(
                run.caller(),
                scope(),
                &run.run,
                &run.lease,
                &Permit,
                &mut prepared,
            )
            .await
            .unwrap()
        {
            DeletionProgress::Committed => {}
            DeletionProgress::Waiting("media_import_recovery") => {
                waiting = true;
                break;
            }
            progress => panic!("expected import wait, got {progress:?}"),
        }
    }
    assert!(waiting);
    let read = h.signed_http(M::RoundDelete, &args, &signed).await.unwrap();
    assert_eq!(read["operation_id"], accepted["operation_id"]);
    assert_eq!(read["data"]["state"], "running");
    assert_eq!(read["data"]["waiting_reason"], "media_import_recovery");
    let state: String = sqlx::query_scalar(
        "SELECT state FROM checklist.commands WHERE principal='fixture:import' AND command_id='capture-recovery-command'",
    ).fetch_one(db).await.unwrap();
    assert_eq!(state, "succeeded");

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
    let mut finished = false;
    for _ in 0..30 {
        match h
            .service
            .advance_deletion(
                run.caller(),
                scope(),
                &run.run,
                &run.lease,
                &Permit,
                &mut prepared,
            )
            .await
            .unwrap()
        {
            DeletionProgress::Committed => {}
            DeletionProgress::Finished => {
                finished = true;
                break;
            }
            progress => panic!("expected deletion continuation, got {progress:?}"),
        }
    }
    assert!(finished);
    let terminal = h.signed_http(M::RoundDelete, &args, &signed).await.unwrap();
    assert_eq!(terminal["operation_id"], accepted["operation_id"]);
    assert_eq!(terminal["data"]["counts"]["storage_job"], 2);
    let state: String = sqlx::query_scalar(
        "SELECT state FROM checklist.commands WHERE principal='fixture:import' AND command_id='capture-recovery-command'",
    ).fetch_one(db).await.unwrap();
    assert_eq!(state, "expired");
}

async fn canceled_round(h: &Harness, title: &str) -> Value {
    let round = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":title}),
        )
        .await;
    h.author(
        A::RoundCancel,
        &json!({
            "round_id":round["id"],"expected_revision":round["revision"],"reason":"Capture fixture"
        }),
    )
    .await
}

async fn delete(h: &Harness, round: &Value) -> Result<Value, String> {
    let args = json!({"round_id":round["id"],"expected_revision":round["revision"],"reason":"Delete capture fixture"});
    let signed = sign_command(&h.fixture, M::RoundDelete.name(), Some(PROJECT), &args).await;
    let accepted = h.signed_http(M::RoundDelete, &args, &signed).await.unwrap();
    let pending = h
        .start(
            serde_json::from_value(accepted["operation_id"].clone()).unwrap(),
            false,
        )
        .await;
    let prepared = h
        .service
        .prepare_deletion(pending.caller(), scope(), &pending.run)
        .await
        .unwrap();
    assert_eq!(
        h.service
            .finish_deletion(
                pending.caller(),
                scope(),
                &pending.run,
                &pending.lease,
                &Permit,
                prepared
            )
            .await
            .unwrap(),
        DeletionProgress::Finished
    );
    h.signed_http(M::RoundDelete, &args, &signed).await
}

async fn capture_owner(h: &Harness, round: &str, intake_id: &str, owner_id: &str) {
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

async fn import_job(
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

async fn attachment(h: &Harness, id: &str, task: Option<&str>, details: Value) {
    sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,details)
        VALUES($1,$2,1,$3,'Captured original','managed','available',$4)")
        .bind(PROJECT).bind(id).bind(task).bind(details).execute(&h.fixture.pool).await.unwrap();
}

async fn managed_object(h: &Harness, name: &str) -> Uuid {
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
