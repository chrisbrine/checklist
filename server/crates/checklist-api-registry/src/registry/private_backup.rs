//! Operator-only backup execution. This module cannot mount an HTTP route.

mod export;
mod restore;
mod retention;

use checklist_domain::{
    backup_records::{Method, RestoreSource},
    identity::Digest,
};
use checklist_object_recovery::{
    backups::{
        CAPTURE_TIMEOUT, CaptureFiles, Captures, ExportRequest, PgDump, PgRestore,
        PortablePublisher, VerifiedRetirement, projection_spool,
    },
    cleanup::{Cleanup, Step, Sweep},
};
use checklist_store_admission::queues::{FailureDisposition, WorkerLane};
use checklist_store_admission::{ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use checklist_store_runtime::{
    Store,
    backup_records::{
        PruneError, RETENTION_JOB_KIND, Retirement, Selection, VerifiedRestore,
        complete_prune_member, next_prune_member, prune_args, prune_preview, stage_prune_batch,
        verify_isolated_restore,
    },
    production::PrivateOperation,
};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

use checklist_object_operations::backups::ExactStorage;

pub struct WorkerStorage {
    pub managed: ExactStorage,
    pub recovery: ExactStorage,
    pub export: ExactStorage,
}

pub struct BackupWorker {
    captures: Captures,
    cleanup: Cleanup,
    portable: PortablePublisher,
    cleanup_sweep: Sweep,
    automatic_clear_after: Option<(String, String)>,
    next_cleanup_sweep: tokio::time::Instant,
    dump: PgDump,
    scratch: PathBuf,
    owner: Uuid,
}

impl BackupWorker {
    pub fn new(
        primary: sqlx::PgPool,
        incarnation: Uuid,
        storage: WorkerStorage,
        dump_program: PathBuf,
        dump_service_file: PathBuf,
        scratch: PathBuf,
    ) -> Result<Self, Error> {
        require_scratch(&scratch)?;
        let WorkerStorage {
            managed,
            recovery,
            export,
        } = storage;
        let captures = Captures::new(
            primary.clone(),
            incarnation,
            managed.clone(),
            recovery.clone(),
        )
        .map_err(|_| Error::Fenced)?;
        let cleanup = Cleanup::new(primary.clone(), incarnation, managed, recovery)
            .map_err(|_| Error::Fenced)?;
        Ok(Self {
            captures,
            cleanup,
            portable: PortablePublisher::new(primary, export),
            cleanup_sweep: Sweep::default(),
            automatic_clear_after: None,
            next_cleanup_sweep: tokio::time::Instant::now(),
            dump: PgDump {
                program: dump_program,
                service_file: dump_service_file,
                service: "checklist-backup".into(),
            },
            scratch,
            owner: Uuid::new_v4(),
        })
    }

    pub async fn turn(&mut self, store: &Store) -> Result<bool, Error> {
        self.periodic_cleanup(store).await?;
        let Some(mut operation) = store.claim_private_operation(self.owner).await? else {
            if self.automatic_retention(store).await? {
                return Ok(true);
            }
            let scheduled = self
                .cleanup_turn(store, checklist_api::object_retention::CLEAR_JOB)
                .await;
            let exact = self.cleanup_turn(store, "retention_bytes").await;
            return Ok(scheduled? || exact?);
        };
        match operation.method() {
            "backup_export" => {
                self.export(&mut operation).await?;
                return Ok(true);
            }
            "restore_preview" | "restore_create" => {
                self.restore(store, &mut operation).await?;
                return Ok(true);
            }
            _ => (),
        }
        if operation.method() != "backup_create" {
            self.prune(&mut operation).await?;
            return Ok(true);
        }
        self.capture(store, &mut operation).await?;
        Ok(true)
    }

    async fn capture(
        &self,
        store: &Store,
        operation: &mut PrivateOperation<'_>,
    ) -> Result<(), Error> {
        let id = operation.id();
        let directory = self.scratch.join(id.to_string());
        create_generation_dir(&directory)?;
        let database = directory.join("database.pg");
        let manifest = directory.join("manifest.json");
        self.captures
            .begin(id)
            .await
            .map_err(|_| Error::RetentionUnproved)?;
        let files = CaptureFiles {
            database: &database,
            manifest: &manifest,
        };
        let capture = self.captures.materialize(id, files, &self.dump);
        let result = renew_during(capture, async || operation.renew().await).await?;
        files
            .retire()
            .await
            .map_err(|_| Error::EffectRequiresReconciliation)?;
        match result {
            Ok(verified) => {
                operation
                    .finish(async move |db| {
                        checklist_api::object_retention::finish_capture(db, id, verified).await
                    })
                    .await?;
                store.rearm_backup_waiters().await?;
            }
            Err(error) => {
                self.captures
                    .abort(id)
                    .await
                    .map_err(|_| Error::EffectRequiresReconciliation)?;
                let code = error.code();
                operation.finish(async move |db| {
                    sqlx::query(
                        "UPDATE checklist.backup_generations SET details=details || jsonb_build_object('failure_code',$2::text)
                         WHERE id=$1 AND state='incomplete'"
                    ).bind(id.to_string()).bind(code).execute(db).await?;
                    Ok(TransactionWork::new(Terminal::Failure {
                        code:code.into(),body:Some(ReceiptBody::Inline(json!({"failure_id":id}))),
                    }))
                }).await?;
            }
        }
        Ok(())
    }

    async fn prune(&self, operation: &mut PrivateOperation<'_>) -> Result<(), Error> {
        let ReceiptBody::Inline(intent) = operation.intent() else {
            return Err(Error::Conflict);
        };
        let method = match operation.method() {
            "backup_prune_preview" => Method::PrunePreview,
            "backup_incomplete_preview" => Method::IncompletePreview,
            "backup_prune" => Method::Prune,
            "backup_incomplete_retire" => Method::IncompleteRetire,
            _ => return Err(Error::NotFound),
        };
        let (selection, reviewed) = prune_args(method, &intent["args"])?;
        if reviewed.is_some() {
            self.manual_prune(operation, selection, reviewed).await?;
        } else {
            operation
                .finish(async |db| {
                    let value = prune_preview(db, selection).await?;
                    Ok(TransactionWork::new(Terminal::Success(
                        ReceiptBody::Inline(value),
                    )))
                })
                .await?;
        }
        Ok(())
    }

    async fn periodic_cleanup(&mut self, store: &Store) -> Result<(), Error> {
        let now = tokio::time::Instant::now();
        if now >= self.next_cleanup_sweep {
            self.next_cleanup_sweep = now + Duration::from_secs(30);
            store.reconcile_private_restore_holds().await?;
            if let Err(error) = self.cleanup.sweep(&mut self.cleanup_sweep).await {
                eprintln!("private object sweep deferred [{}]", error.code());
            }
            if let Err(error) = store
                .automatic_clear_turn(&mut self.automatic_clear_after)
                .await
            {
                eprintln!("private clear schedule deferred [{}]", error.code());
            }
        }
        Ok(())
    }
}

fn prune_refusal(result: Result<(), PruneError>) -> Result<Option<&'static str>, Error> {
    match result {
        Ok(()) => Ok(None),
        Err(PruneError::Store(error)) => Err(error),
        Err(error) => Ok(Some(error.code())),
    }
}

fn restore_failure(code: &str) -> Terminal {
    Terminal::Failure {
        code: code.into(),
        body: None,
    }
}

fn require_scratch(path: &Path) -> Result<(), Error> {
    let data = std::fs::symlink_metadata(path).map_err(|_| Error::Fenced)?;
    if !path.is_absolute() || !data.is_dir() || data.file_type().is_symlink() {
        return Err(Error::Fenced);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if data.permissions().mode() & 0o077 != 0 {
            return Err(Error::Fenced);
        }
    }
    Ok(())
}

fn create_generation_dir(path: &Path) -> Result<(), Error> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => require_scratch(path),
        Err(_) => Err(Error::Fenced),
    }
}

async fn renew_during<T>(
    effect: impl std::future::Future<Output = T>,
    mut renew: impl AsyncFnMut() -> Result<(), Error>,
) -> Result<T, Error> {
    tokio::pin!(effect);
    let mut renewal = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(10),
        Duration::from_secs(10),
    );
    renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _result = &mut effect => return Ok(_result),
            _ = renewal.tick() => renew().await?,
        }
    }
}
