#[path = "backup_gear.rs"]
mod backup_gear;
pub(crate) use backup_gear::serial;
use backup_gear::*;

#[path = "revoked_clear.rs"]
mod revoked_clear;
pub(crate) use revoked_clear::{RevokeAt, clear_revoked, restart_before_protected_copy};
#[path = "lifecycle.rs"]
mod lifecycle;
pub(crate) use lifecycle::exercise;
#[path = "portable_export.rs"]
mod portable_export;
use portable_export::portable;
#[path = "schedule.rs"]
mod schedule;
use schedule::retirement_order;
pub(crate) use schedule::{held_candidates, large_schedule, reason_parity, schedule_page_bytes};

use crate::identity_fixture::{
    Fixture, OTHER_PROJECT, OWNER_ID, OWNER_PRINCIPAL, PROJECT, sign_command,
};
use checklist_api::backup_records as backup_api;
use checklist_api_objects::object_retention::{self as api, Routes};
use checklist_domain::backup_records::Method;
use checklist_object_operations::{
    backups::{ExactStorage, StoredObject},
    portable_read::PartRequest,
    versions::Issuer,
};
use checklist_object_recovery::{
    backups::{
        CaptureFiles, PortablePart, PortableProject, PortablePublisher, PortableTicket,
        register_projection,
    },
    cleanup::Error,
    cleanup::{Cleanup, Filter, Step, WorkerPermit},
};
use checklist_store_admission::queues::{Lease, WorkerLane};
use checklist_store_admission::{OperationRun, ReceiptBody, ReceiptOutcome, Scope, Terminal};
use checklist_store_runtime::backup_records::BackupRecords;
use checklist_store_runtime::identity::Mutation;
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use std::{
    env,
    sync::Arc,
    time::{Duration, Instant},
};
use time::OffsetDateTime;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};
use uuid::Uuid;

/// The retention gear: the shared backup gear plus the clear-schedule routes, cleanup and
/// portable publisher that only the retention cases read.
struct Gear {
    backup: BackupGear,
    routes: Routes,
    cleanup: Cleanup,
    publisher: PortablePublisher,
}

extend_backup_gear!(Gear);

impl Gear {
    async fn new() -> Self {
        let (backup, objects, _backup_root) =
            BackupGear::open(Arc::new(Fixture::new().await)).await;
        let incarnation = backup.f.store.identity().incarnation;
        let routes = Routes::new(
            backup.f.service.clone(),
            backup.f.pool.clone(),
            incarnation,
            &[83; 32],
            objects,
        );
        let pool = || backup.f.pool.clone();
        let cleanup = Cleanup::new(
            pool(),
            incarnation,
            backup.managed.clone(),
            backup.recovery.clone(),
        )
        .unwrap();
        let publisher = PortablePublisher::new(pool(), backup.exports.clone());
        Self {
            backup,
            routes,
            cleanup,
            publisher,
        }
    }

    async fn apply(&self, schedule: Uuid, digest: &str) -> Uuid {
        let args = json!({"schedule_id":schedule,"digest":digest});
        let proof = sign_command(&self.f, api::CLEAR_APPLY, Some(PROJECT), &args).await;
        let call = || {
            self.routes
                .apply(&self.f.owner.access_token, PROJECT, &args, proof.mutation())
        };
        let receipt = call().await.unwrap().outcome;
        assert_eq!(call().await.unwrap().outcome, receipt);
        let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(body))) = receipt else {
            panic!("signed exact apply refused: {receipt:?}");
        };
        body["job_id"].as_str().unwrap().parse().unwrap()
    }
}

async fn claim(f: &Fixture, job: Uuid) -> (WorkerPermit, Lease) {
    let owner = Uuid::new_v4();
    let lane = WorkerLane {
        kind: api::CLEAR_JOB,
        machine_id: None,
        owner,
    };
    let lease = f.store.claim_jobs(&lane, 1).await.unwrap().pop().unwrap();
    assert_eq!(lease.target_id, job.to_string());
    let (job_id,epoch):(Uuid,i64)=sqlx::query_as(
        "SELECT id,lease_epoch FROM checklist.worker_jobs WHERE target_id=$1 AND kind=$2 AND lease_owner=$3",
    ).bind(job.to_string()).bind(api::CLEAR_JOB).bind(owner).fetch_one(&f.pool).await.unwrap();
    (
        WorkerPermit {
            job_id,
            owner,
            epoch,
        },
        lease,
    )
}

async fn hold(pool: &PgPool, id: Uuid, name: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO checklist.storage_holds(id,object_id,revision,kind,state)
                 VALUES($1,$2,1,'check','active')",
    )
    .bind(name)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn reserve_trash(
    g: &Gear,
    object: Uuid,
    live: &checklist_object_operations::backend::Locator,
    worker: WorkerPermit,
) -> (Uuid, checklist_object_operations::backend::Locator) {
    let intent = Uuid::new_v4();
    let trash = g
        .managed
        .locator(&format!("trash/held/2000-01-01/{object}/{intent}"))
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_removal_intents
           (id,object_id,live_revision,live_locator,trash_locator,state,cleanup_worker_id)
         VALUES($1,$2,1,$3,$4,'copying',$5)",
    )
    .bind(intent)
    .bind(object)
    .bind(sqlx::types::Json(live))
    .bind(sqlx::types::Json(&trash))
    .bind(worker.job_id)
    .execute(&g.f.pool)
    .await
    .unwrap();
    (intent, trash)
}
