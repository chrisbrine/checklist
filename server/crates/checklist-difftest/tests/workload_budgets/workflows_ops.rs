//! Operational workflows: retention, background queues (productive + empty poll), and backups (preseal + capture).

use super::fixture::WorkloadFixture;
use super::fixture_seed::{QUEUE_EMPTY_KIND, QUEUE_PRODUCTIVE_KIND};
use super::runner::{StepOutcome, WorkflowMeasurement, measure_workflow};
use crate::identity_fixture::{OWNER_ID, OWNER_PRINCIPAL, sign_command};
use checklist_api::backup_records as backup_api;
use checklist_api_objects::object_retention as retention_api;
use checklist_domain::backup_records::Method;
use checklist_object_operations::StorageError;
use checklist_object_recovery::backups::{CaptureFiles, SnapshotWriter};
use checklist_store_admission::{
    Access, Authorize, Caller, IssuerKind, ReceiptOutcome, Scope, queues::WorkerLane,
};
use checklist_store_runtime::backup_records::BackupRecords;
use serde_json::json;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

struct StubDump;

impl SnapshotWriter for StubDump {
    async fn write(
        &self,
        _snapshot: &str,
        out: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<(), StorageError> {
        out.write_all(b"PGDMP-wl-synthetic-snapshot")
            .await
            .map_err(|_| StorageError::Unproved)
    }
}

struct AllowRunner;

impl Authorize for AllowRunner {
    async fn authorize(
        &self,
        _: &mut sqlx::PgConnection,
        _: Caller<'_>,
        _: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), checklist_store_core::Error> {
        Ok(())
    }
}

fn owner_caller() -> Caller<'static> {
    Caller::Issuer {
        id: OWNER_ID,
        principal: OWNER_PRINCIPAL,
        kind: IssuerKind::OwnerDevice,
        generation: 1,
        authority_epoch: 1,
    }
}

pub(crate) async fn run_retention_step(wf: &WorkloadFixture) {
    wf.f.store.retention_scan_turn().await.unwrap();
    let _ =
        wf.f.store
            .closed_evidence_turn(Uuid::new_v4())
            .await
            .unwrap();
}

pub(crate) async fn run_retention(wf: &WorkloadFixture) -> Vec<WorkflowMeasurement> {
    let m_scan = measure_workflow(wf, "retention_scan_turn", "retention", || async {
        run_retention_step(wf).await;
        StepOutcome {
            useful_results: 1,
            empty_claims: 0,
            app_result_bytes: 0,
        }
    })
    .await;
    vec![m_scan]
}

pub(crate) async fn run_background_queues(wf: &WorkloadFixture) -> Vec<WorkflowMeasurement> {
    let prod_lane = WorkerLane {
        kind: QUEUE_PRODUCTIVE_KIND,
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let m_prod = measure_workflow(
        wf,
        "queue_claim_productive",
        "background_queues",
        || async {
            let leases = wf.f.store.claim_jobs(&prod_lane, 4).await.unwrap();
            let claimed = leases.len() as u64;
            assert_eq!(claimed, 4, "expected 4 seeded productive worker jobs");
            for lease in &leases {
                wf.f.store.complete_job(lease).await.unwrap();
            }
            StepOutcome {
                useful_results: claimed,
                empty_claims: 0,
                app_result_bytes: claimed * 64,
            }
        },
    )
    .await;

    let empty_lane = WorkerLane {
        kind: QUEUE_EMPTY_KIND,
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let m_empty = measure_workflow(
        wf,
        "queue_claim_empty_poll",
        "background_queues",
        || async {
            let mut empties = 0_u64;
            for _ in 0..5 {
                let leases = wf.f.store.claim_jobs(&empty_lane, 4).await.unwrap();
                assert!(leases.is_empty(), "empty lane must return zero leases");
                empties += 1;
            }
            StepOutcome {
                useful_results: 0,
                empty_claims: empties,
                app_result_bytes: 0,
            }
        },
    )
    .await;
    vec![m_prod, m_empty]
}

pub(crate) async fn run_backups(wf: &WorkloadFixture) -> Vec<WorkflowMeasurement> {
    let m_preseal = run_backup_preseal(wf).await;
    let m_capture = run_backup_capture(wf).await;
    vec![m_preseal, m_capture]
}

async fn run_backup_preseal(wf: &WorkloadFixture) -> WorkflowMeasurement {
    measure_workflow(wf, "backup_preseal_batch", "backups", || async {
        let counts = wf.capture.preseal_batch(64).await.unwrap();
        wf.capture.sweep_presealed_orphans(64).await.unwrap();
        assert!(
            counts.encrypted > 0,
            "expected preseal to seal synthetic objects"
        );
        StepOutcome {
            useful_results: counts.encrypted,
            empty_claims: 0,
            app_result_bytes: counts.encrypted * 1024,
        }
    })
    .await
}

async fn run_backup_capture(wf: &WorkloadFixture) -> WorkflowMeasurement {
    measure_workflow(wf, "backup_incremental_capture", "backups", || async {
        let backup_svc = BackupRecords::new(wf.f.store.clone(), wf.f.service.clone());
        let args = json!({"reason": "wl-budget-capture"});
        let proof = sign_command(&wf.f, Method::Create.name(), None, &args).await;
        let receipt = backup_api::submit(
            &backup_svc,
            &wf.f.owner.access_token,
            None,
            Method::Create,
            &args,
            proof.mutation(),
        )
        .await
        .unwrap();
        let ReceiptOutcome::Operation(op) = receipt.outcome else {
            panic!("expected backup_create operation");
        };
        let logical_bytes = execute_backup_op(wf, op.id).await;
        StepOutcome {
            useful_results: 1,
            empty_claims: 0,
            app_result_bytes: logical_bytes,
        }
    })
    .await
}

async fn execute_backup_op(wf: &WorkloadFixture, op_id: Uuid) -> u64 {
    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let lease =
        wf.f.store
            .claim_jobs(&lane, 1)
            .await
            .unwrap()
            .pop()
            .unwrap();
    let run =
        wf.f.store
            .start_operation(
                owner_caller(),
                Scope::Installation,
                op_id,
                &lease,
                &AllowRunner,
            )
            .await
            .unwrap();
    wf.capture.begin(op_id).await.unwrap();
    let db_file = wf.scratch_dir.join(format!("db-{op_id}"));
    let mf_file = wf.scratch_dir.join(format!("mf-{op_id}"));
    let files = CaptureFiles {
        database: &db_file,
        manifest: &mf_file,
    };
    let verified = wf
        .capture
        .materialize(op_id, files, &StubDump)
        .await
        .unwrap();
    let logical_bytes = verified.logical_bytes.max(0) as u64;
    files.retire().await.unwrap();
    let mut cell = Some(verified);
    wf.f.store
        .finish_operation(
            (owner_caller(), Scope::Installation),
            &run,
            &lease,
            &AllowRunner,
            async |tx| retention_api::finish_capture(tx, op_id, cell.take().unwrap()).await,
        )
        .await
        .unwrap();
    logical_bytes
}
