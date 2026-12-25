use crate::{
    harness::{Harness, Permit, fault, scope},
    identity_fixture::{OTHER_PROJECT, PROJECT, Signed, sign_command},
};
use checklist_store_admission::{OperationState, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::Method as M;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn delete_with_fence(h: &Harness, round: &Value, item: &Value, trace: &mut Value) {
    let id = round["id"].as_str().unwrap();
    let target = item["target"]["id"].as_str().unwrap();
    let (original, reader) = seed_protected_files(&h.fixture.pool, id, target).await;
    let current = h
        .query(M::DecisionList, &json!({"round_id":id,"limit":1}), true)
        .await
        .unwrap();
    let cursor = current["next_cursor"].clone();
    let (old_args, retained) = assert_old_revision_conflict(h, round, id).await;
    let args = json!({"round_id":id,"expected_revision":round["revision"],"reason":"Delete exact closed review"});
    assert_fence_conflict(h, round, id, &args, trace).await;
    let (fresh, wire) = delete_with_exact_revision(h, &args).await;
    let data = &wire["data"];
    assert_file_receipts(data, trace);
    assert_reader_hold(&h.fixture.pool, data, reader).await;
    assert_deletion_read_scope(h, id, data).await;
    trace["retired_command"] = json!(h.deletion_receipt(&old_args, &retained).await.unwrap_err());
    trace["round_absent"] = json!(
        h.query(
            M::DecisionList,
            &json!({"round_id":id,"cursor":cursor}),
            true
        )
        .await
        .unwrap_err()
    );
    assert_retained_receipt(h, id, original, &fresh).await;
}

async fn seed_protected_files(pool: &sqlx::PgPool, id: &str, target: &str) -> (Uuid, Uuid) {
    let original = Uuid::new_v4();
    let reader = Uuid::new_v4();
    let object = sqlx::query("INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
        bucket,object_key,display_name,size,sha256,state,hold,created_at,updated_at)
        VALUES($1,$1,$2,'media',1,1,'fixture','projects/fixture/shared/3gc/v1/take.wav','take.wav',12,
            sha256('protected bytes'::bytea),'available',true,clock_timestamp(),clock_timestamp())")
        .bind(original).bind(PROJECT).execute(pool).await.unwrap();
    assert_eq!(object.rows_affected(), 1);
    sqlx::query("INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,active)
        VALUES($1,'media_item_target',$2,'original',$3,true)").bind(original).bind(target).bind(PROJECT)
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
        bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
        VALUES($1,$1,$2,'media',1,1,'fixture','projects/fixture/shared/3gc/v1/reader.wav','reader.wav',12,
            sha256('reader bytes'::bytea),'available',clock_timestamp(),clock_timestamp())")
        .bind(reader).bind(PROJECT).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,active)
        VALUES($1,'media_item_target',$2,'original',$3,true)").bind(reader).bind(target).bind(PROJECT)
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.storage_holds(id,project_id,object_id,kind,state,revision,expires_at,details) VALUES
        ('3gc-reader',$1,$2,'reader','active',1,clock_timestamp()+interval '5 minutes',jsonb_build_object('media_target_id',$3::text))")
        .bind(PROJECT).bind(reader).bind(target).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,title,purged) VALUES($1,$2,'ID-100',1,'Purged fixture ticket',true)")
        .bind(PROJECT).bind(id).execute(pool).await.unwrap();

    (original, reader)
}

async fn assert_old_revision_conflict(h: &Harness, round: &Value, id: &str) -> (Value, Signed) {
    let retained = sign_command(&h.fixture,M::RoundDelete.name(),Some(PROJECT),&json!({
        "round_id":id,"expected_revision":round["revision"].as_i64().unwrap()+9,"reason":"Stale prior terminal"
    })).await;
    let old_args = json!({"round_id":id,"expected_revision":round["revision"].as_i64().unwrap()+9,"reason":"Stale prior terminal"});
    let old = h.deletion_receipt(&old_args, &retained).await.unwrap();
    let pending = h.start_accepted(&old).await;
    let prepared = pending.prepare_deletion(h).await;
    pending.finish_deletion(h, prepared).await.unwrap();
    assert_eq!(
        h.deletion_receipt(&old_args, &retained).await.unwrap_err(),
        "REVISION_CONFLICT"
    );

    (old_args, retained)
}

async fn assert_fence_conflict(
    h: &Harness,
    round: &Value,
    id: &str,
    args: &Value,
    trace: &mut Value,
) {
    let (failed, _, pending) = h.start_owner_deletion(args).await;
    let prepared = pending.prepare_deletion(h).await;
    sqlx::query("UPDATE checklist.media_records SET details=details || '{\"synthetic_same_revision\":true}'::jsonb WHERE id=$1")
        .bind(id).execute(&h.fixture.pool).await.unwrap();
    pending.finish_deletion(h, prepared).await.unwrap();
    let op = pending.operation(h).await;
    let OperationState::Failed(Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(details)),
    }) = op.state
    else {
        panic!("fence result: {op:?}");
    };
    trace["fence_conflict"] = json!(code);
    assert_eq!(details["record_id"], id);
    assert!(details["preparation_seconds"].as_f64().unwrap() >= 0.0);
    assert_eq!(
        h.deletion_receipt(args, &failed).await.unwrap_err(),
        "MEDIA_CONTEXT_CHANGED"
    );
    assert_eq!(h.header(&round["id"], false).await["state"], "canceled");
}

async fn delete_with_exact_revision(h: &Harness, args: &Value) -> (Signed, Value) {
    let (fresh, _, pending) = h.start_owner_deletion(args).await;
    let prepared = pending.prepare_deletion(h).await;
    pending.finish_deletion(h, prepared).await.unwrap();
    let wire = h.deletion_receipt(args, &fresh).await.unwrap();
    let replay = h.deletion_receipt(args, &fresh).await.unwrap();
    assert_eq!(wire, replay);
    (fresh, wire)
}

fn assert_file_receipts(data: &Value, trace: &mut Value) {
    assert_eq!(data["deleted"], true);
    let files = data["files"].as_array().unwrap();
    assert!(
        files
            .iter()
            .any(|file| file["reason"] == "reader_hold" && file["status"] == "held")
    );
    trace["keep_original"] = files
        .iter()
        .find(|file| file["reason"] == "keep_original")
        .unwrap()["status"]
        .clone();
}

async fn assert_reader_hold(pool: &sqlx::PgPool, data: &Value, reader: Uuid) {
    let job = data["byte_deletion_receipt_id"].as_str().unwrap();
    let mut blocked = pool.begin().await.unwrap();
    assert!(
        checklist_store_media_decisions::recheck_round_item(
            &mut blocked,
            PROJECT,
            job,
            reader,
            None
        )
        .await
        .is_err()
    );
    blocked.rollback().await.unwrap();
    sqlx::query("UPDATE checklist.storage_holds SET state='released' WHERE id='3gc-reader'")
        .execute(pool)
        .await
        .unwrap();
    let mut reopened = pool.begin().await.unwrap();
    let descriptor = checklist_store_media_decisions::recheck_round_item(
        &mut reopened,
        PROJECT,
        job,
        reader,
        None,
    )
    .await
    .unwrap();
    assert_eq!(descriptor.object_id, reader);
    assert!(descriptor.reason.is_none());
    reopened.rollback().await.unwrap();
}

async fn assert_deletion_read_scope(h: &Harness, id: &str, data: &Value) {
    let observed = h
        .query(M::DeletionGet, &json!({"round_id":id}), true)
        .await
        .unwrap();
    assert_eq!(
        observed["byte_deletion_receipt_id"],
        data["byte_deletion_receipt_id"]
    );
    assert_eq!(observed["files"], data["files"]);
    assert!(
        h.service
            .read(
                &h.fixture.owner.access_token,
                M::DeletionGet,
                OTHER_PROJECT,
                &json!({"round_id":id})
            )
            .await
            .is_err()
    );
}

async fn assert_retained_receipt(h: &Harness, id: &str, original: Uuid, fresh: &Signed) {
    let observed: (String, bool, bool) = sqlx::query_as("SELECT
        (SELECT state FROM checklist.objects WHERE id=$1),
        EXISTS(SELECT FROM checklist.tickets WHERE project_id=$2 AND id=$3),
        EXISTS(SELECT FROM checklist.events WHERE project_id=$2 AND kind='media_history_redacted' AND payload='{}')")
        .bind(original).bind(PROJECT).bind(id).fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(observed, ("available".into(), true, true));
    let receipt = h
        .fixture
        .service
        .owner_receipt(
            &h.fixture.owner.access_token,
            Some(PROJECT),
            fresh.mutation().command_id,
        )
        .await
        .unwrap();
    assert!(matches!(receipt.outcome, ReceiptOutcome::Operation(_)));
}

pub(super) async fn deletion_without_ticket_fences_a_preexisting_store_preview(h: &Harness) {
    let preview = start_store_preview(h).await;
    let before = removal_epochs(&h.fixture.pool).await;
    let args = unlinked_delete_args(h).await;
    assert_unlinked_deletion(h, &args).await;
    let after = removal_epochs(&h.fixture.pool).await;
    assert_eq!(after, (before.0 + 1, before.1 + 1, before.2));
    let error = h
        .fixture
        .store
        .finish_operation(
            (preview.caller(), scope()),
            &preview.run,
            &preview.lease,
            &Permit,
            async |_db| {
                panic!("selected-file result ran after its captured store epoch was retired")
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "OPERATION_INTERRUPTED");
    // It wrote nothing, so it is queued again and finishes under the new epoch.
    let again = h.start(preview.id, false).await;
    let done = ReceiptBody::Inline(json!({"fixture":"after the removal"}));
    let authority = (again.caller(), scope());
    h.fixture
        .store
        .finish_operation(authority, &again.run, &again.lease, &Permit, async |_db| {
            Ok(checklist_store_admission::TransactionWork::new(
                Terminal::Success(done),
            ))
        })
        .await
        .unwrap();
}

async fn start_store_preview(h: &Harness) -> crate::harness::Pending {
    use checklist_store_media_intake::Method as Intake;
    let other = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Independent preview"}),
        )
        .await;
    let selected = json!({"round_id":other["id"],"sources":[{"object_id":Uuid::new_v4()}]});
    let signed = sign_command(&h.fixture, Intake::Preview.name(), Some(PROJECT), &selected).await;
    let receipt = h
        .intake
        .write(
            &h.fixture.owner.access_token,
            Intake::Preview,
            PROJECT,
            &selected,
            signed.mutation(),
        )
        .await
        .map_err(fault)
        .unwrap();
    let ReceiptOutcome::Operation(op) = receipt.outcome else {
        panic!("preview should be queued");
    };
    h.start(op.id, false).await
}

async fn removal_epochs(db: &sqlx::PgPool) -> (i64, i64, i64) {
    sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT s.epoch,p.epoch,x.epoch FROM checklist.store_removal_fence s
        JOIN checklist.project_removal_fences p ON p.project_id=$1
        JOIN checklist.project_removal_fences x ON x.project_id=$2",
    )
    .bind(PROJECT)
    .bind(OTHER_PROJECT)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn unlinked_delete_args(h: &Harness) -> Value {
    let round = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Round without a ticket"}),
        )
        .await;
    let round_id = round["id"].as_str().unwrap();
    let canceled = h
        .author(
            A::RoundCancel,
            &json!({"round_id":round_id,"reason":"Explicit retirement",
        "expected_revision":round["revision"]}),
        )
        .await;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM checklist.tickets WHERE id=$1)")
            .bind(round_id)
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap();
    assert!(!exists);
    json!({"round_id":round_id,"expected_revision":canceled["revision"],"reason":"No ticket shares this round ID"})
}

async fn assert_unlinked_deletion(h: &Harness, args: &Value) {
    let (command, _, run) = h.start_owner_deletion(args).await;
    let prepared = run.prepare_deletion(h).await;
    let changed = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Unrelated intervening commit"}),
        )
        .await;
    run.finish_deletion(h, prepared).await.unwrap();
    let result = h.deletion_receipt(args, &command).await.unwrap();
    assert_eq!(result["data"]["deleted"], true);
    assert_eq!(result["data"]["files"], json!([]));
    assert_eq!(h.header(&changed["id"], false).await["state"], "draft");
}
