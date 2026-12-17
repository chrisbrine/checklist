use crate::identity_fixture::{
    Fixture, Key, OWNER_ID, OWNER_PRINCIPAL, PROJECT, command_digest, error_code, machine_approval,
    native_binding, pair, sign_command,
};
use checklist_api::{backup_records as api, communication};
use checklist_domain::{
    backup_records::{Method, RestoreSource},
    identity::{Audience, Digest, EnrollmentPurpose, KeyPurpose, Permission},
};
use checklist_store_admission::queues::{Lease, WorkerLane};
use checklist_store_admission::{
    Access, Authorize, Caller, Interruption, IssuerKind, OperationRun, OperationState, ReceiptBody,
    ReceiptOutcome, Scope, Terminal, TransactionWork,
};
use checklist_store_backup_records as records;
use checklist_store_backup_records::{Selection, VerifiedBackup};
use checklist_store_core::Error;
use checklist_store_identity::owner::OwnerHeaders;
use checklist_store_records_service::backup_records as record_service;
use checklist_store_records_service::backup_records::{
    PreviewProject, PreviewSummary, RestoreResult, UnavailableContent, VerifiedRestore,
};
use checklist_store_runtime::backup_records::BackupRecords;
use checklist_store_runtime::identity::Mutation;
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use tokio::{sync::oneshot, time::timeout};
use uuid::Uuid;

#[path = "recovery.rs"]
mod recovery;
use recovery::recovery;
#[path = "admission_races.rs"]
mod admission_races;
use admission_races::kept;
pub(crate) use admission_races::{
    accepted_restore_protects_source_before_claim, backup_publication_and_prune_share_the_fence,
    interrupted_restore_replay_is_receipt_only,
};
#[path = "inventory.rs"]
mod inventory;
pub(crate) use inventory::{
    large_restore_preview_preserves_the_owner_projection,
    retention_counts_only_verified_usable_generations, retention_crosses_inventory_pages,
    retention_protects_the_pre_upgrade_backup, retention_uses_signed_installation_count,
};
#[path = "restore.rs"]
mod restore;
use restore::restore_and_retention;
#[path = "consent.rs"]
mod consent;
use consent::consent;

#[path = "owner_proof.rs"]
mod owner_proof;
pub(crate) use owner_proof::owner_commands_refuse_invalid_proof_before_admission;
#[path = "protect_upgrade.rs"]
mod protect_upgrade;
pub(crate) use protect_upgrade::{
    operator_protect_upgrade_marks_verified_backup_and_refuses_invalid,
    operator_protect_upgrade_serializes_with_publication_under_api_role,
};

struct Runner;

impl Authorize for Runner {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        assert_eq!(caller.principal(), OWNER_PRINCIPAL);
        assert_eq!(scope, Scope::Installation);
        Ok(())
    }
}

fn owner() -> Caller<'static> {
    Caller::Issuer {
        id: OWNER_ID,
        principal: OWNER_PRINCIPAL,
        kind: IssuerKind::OwnerDevice,
        generation: 1,
        authority_epoch: 1,
    }
}

fn inline(result: Terminal) -> Value {
    match result {
        Terminal::Success(ReceiptBody::Inline(data)) => data,
        other => panic!("expected success, got {other:?}"),
    }
}

fn complete(outcome: ReceiptOutcome) -> Value {
    match outcome {
        ReceiptOutcome::Terminal(terminal) => inline(terminal),
        other => panic!("expected terminal result, got {other:?}"),
    }
}

async fn submit(
    f: &Fixture,
    service: &BackupRecords,
    method: Method,
    args: Value,
) -> ReceiptOutcome {
    let signed = sign_command(f, method.name(), None, &args).await;
    api::submit(
        service,
        &f.owner.access_token,
        None,
        method,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap()
    .outcome
}

async fn start(f: &Fixture, outcome: ReceiptOutcome) -> (Uuid, Lease, OperationRun) {
    let ReceiptOutcome::Operation(operation) = outcome else {
        panic!("expected queued operation");
    };
    assert_eq!(operation.state, OperationState::Queued);
    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let lease = f.store.claim_jobs(&lane, 1).await.unwrap().pop().unwrap();
    assert_eq!(lease.target_id, operation.id.to_string());
    let run = f
        .store
        .start_operation(owner(), Scope::Installation, operation.id, &lease, &Runner)
        .await
        .unwrap();
    (operation.id, lease, run)
}

async fn state(f: &Fixture, id: Uuid) -> OperationState {
    f.store
        .operation_get(owner(), Scope::Installation, id, &Runner)
        .await
        .unwrap()
        .state
}

struct Capture {
    operation: Uuid,
    lease: Lease,
    run: OperationRun,
    verified: VerifiedBackup,
}

async fn stage_backup(f: &Fixture, service: &BackupRecords, age: i64) -> Capture {
    let outcome = submit(
        f,
        service,
        Method::Create,
        json!({"qualification_name":"audit"}),
    )
    .await;
    let (operation, lease, run) = start(f, outcome).await;
    let id = operation.to_string();
    let manifest = Uuid::new_v4();
    let digest = Digest::hash(id.as_bytes());
    sqlx::query("INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,bucket_role,
        object_key,display_name,size,sha256,state,created_at,updated_at)
        VALUES($1,$1,'backup_manifest',1,1,'checklist-recovery','operator_recovery',$2,'Synthetic manifest',64,$3,
           'available',clock_timestamp(),clock_timestamp())")
        .bind(manifest).bind(format!("system/backups/{id}/manifest/{manifest}")).bind(digest.as_bytes())
        .execute(&f.pool).await.unwrap();
    let captured = OffsetDateTime::now_utc() - Duration::days(age);
    sqlx::query("INSERT INTO checklist.backup_generations(id,revision,state,created_at) VALUES($1,1,'capturing',$2)")
        .bind(&id).bind(captured).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.backup_capture_barriers(backup_id,state,source_head,source_snapshot_digest)
                  VALUES($1,'capturing',0,$2)")
        .bind(&id).bind(digest.as_bytes()).execute(&f.pool).await.unwrap();
    Capture {
        operation,
        lease,
        run,
        verified: VerifiedBackup {
            manifest_object: manifest,
            manifest_sha256: digest,
            object_count: 0,
            logical_bytes: 0,
            captured_project_ids: vec![PROJECT.into()],
            object_manifest_digest: None,
            telemetry: None,
        },
    }
}

async fn backup(f: &Fixture, service: &BackupRecords, age: i64) -> (String, Digest) {
    let Capture {
        operation,
        lease,
        run,
        verified,
    } = stage_backup(f, service, age).await;
    let id = operation.to_string();
    let digest = verified.manifest_sha256;
    f.store
        .finish_operation(
            (owner(), Scope::Installation),
            &run,
            &lease,
            &Runner,
            async |db| record_service::publish_verified_backup(db, operation, verified).await,
        )
        .await
        .unwrap();
    let protected: (i32, String, String) = sqlx::query_as("SELECT c.protected_refcount,
        g.details->>'qualification_name',c.result->>'qualification_name' FROM checklist.backup_generations g
        JOIN checklist.commands c ON (c.principal,c.command_id)=(g.receipt_principal,g.receipt_command_id) WHERE g.id=$1")
        .bind(&id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(protected, (1, "audit".into(), "audit".into()));
    (id, digest)
}

async fn preview(f: &Fixture) -> Value {
    preview_selection(f, Selection::Complete).await
}

async fn preview_selection(f: &Fixture, selection: Selection) -> Value {
    let mut tx = f.pool.begin().await.unwrap();
    let reply = records::prune_preview(&mut tx, selection).await.unwrap();
    tx.commit().await.unwrap();
    reply
}

pub(crate) async fn run() -> Value {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (committed, first_error) = recovery(&f, &service).await;
    let consent = consent(&f, &service).await;
    let (retention, restore) = restore_and_retention(&f, &service).await;
    json!({"committed":committed,"first_error":first_error,"retention":retention,"consent":consent,"restore":restore})
}
