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
        PortablePublisher, VerifiedRetirement, WalSnapshotConfig, projection_spool,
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
        complete_prune_member, next_prune_member, prune_args, stage_prune_batch,
        verify_isolated_restore,
    },
    production::PrivateOperation,
};
use std::{path::PathBuf, time::Duration};
use uuid::Uuid;

use checklist_object_operations::{StorageError, backups::ExactStorage};
use checklist_store_backup_records::{
    attention::record_capture_failure,
    scratch::{
        create_generation_dir, pending_generation_scratch_ids, preview_retirement, require_scratch,
        retire_generation_scratch, retire_terminal_scratch,
    },
    validation::retirement_method,
};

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

    pub fn with_wal_state_dir(mut self, dir: PathBuf) -> Self {
        self.captures = self.captures.with_wal_config(WalSnapshotConfig::new(dir));
        self
    }

    pub async fn turn(&mut self, store: &Store) -> Result<bool, Error> {
        self.periodic_cleanup(store).await?;
        if self.reconcile_exhausted_capture(store).await? || self.drain_retiring(store).await? {
            return Ok(true);
        }
        let Some(mut operation) = store.claim_private_operation(self.owner).await? else {
            return self.idle_turn(store).await;
        };
        self.dispatch_operation(store, &mut operation).await?;
        Ok(true)
    }

    async fn dispatch_operation(
        &mut self,
        store: &Store,
        operation: &mut PrivateOperation<'_>,
    ) -> Result<(), Error> {
        match operation.method() {
            "backup_export" => self.export(operation).await,
            "restore_preview" | "restore_create" => self.restore(store, operation).await,
            "backup_create" => self.capture(store, operation).await,
            _ => self.prune(operation).await,
        }
    }

    async fn reconcile_exhausted_capture(&self, store: &Store) -> Result<bool, Error> {
        let Some(id) = store.next_exhausted_backup_create().await? else {
            return Ok(false);
        };
        match self.captures.abort(id).await {
            Ok(()) | Err(StorageError::Changed) => (),
            Err(_) => return Err(Error::EffectRequiresReconciliation),
        }
        if let Err(error) = retire_generation_scratch(&self.scratch, id).await {
            eprintln!("private exhausted capture scratch deferred [{error:?}]");
        }
        let finished = store.finish_exhausted_backup_create(id).await?;
        if finished {
            store.rearm_backup_waiters().await?;
        }
        Ok(finished)
    }

    async fn idle_turn(&mut self, store: &Store) -> Result<bool, Error> {
        if self.automatic_retention(store).await? {
            return Ok(true);
        }
        let scheduled = self
            .cleanup_turn(store, checklist_api::object_retention::CLEAR_JOB)
            .await;
        let exact = self.cleanup_turn(store, "retention_bytes").await;
        if scheduled? || exact? {
            return Ok(true);
        }
        match self.captures.preseal_batch(64).await {
            Ok(counts) => {
                Ok(counts.encrypted + counts.reflinked + counts.copied + counts.reused > 0)
            }
            Err(error) => {
                eprintln!("private object preseal deferred [{}]", error.code());
                Ok(false)
            }
        }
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
        let t_begin = tokio::time::Instant::now();
        match self.captures.begin(id).await {
            Ok(()) => (),
            Err(StorageError::Busy) => return operation.yield_work().await,
            Err(_) => return Err(Error::RetentionUnproved),
        }
        let begin_ms = t_begin.elapsed().as_millis() as u64;
        let files = CaptureFiles {
            database: &database,
            manifest: &manifest,
        };
        let capture = self.materialize_with_drain_retry(id, files);
        let result = renew_during(capture, async || operation.renew().await).await?;
        files
            .retire()
            .await
            .map_err(|_| Error::EffectRequiresReconciliation)?;
        match result {
            Ok(mut verified) => {
                verified.telemetry.phase_ms.begin_ms = begin_ms;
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
                let source = match error {
                    StorageError::CaptureSourceMissing(object) => Some(object),
                    _ => None,
                };
                operation
                    .finish(async move |db| {
                        record_capture_failure(db, id, error.code(), source).await
                    })
                    .await?;
            }
        }
        Ok(())
    }

    async fn materialize_with_drain_retry(
        &self,
        id: Uuid,
        files: CaptureFiles<'_>,
    ) -> Result<checklist_object_recovery::backups::VerifiedCapture, StorageError> {
        for attempt in 0..20 {
            match self.captures.materialize(id, files, &self.dump).await {
                Err(StorageError::CaptureBlocked) if attempt < 19 => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                outcome => return outcome,
            }
        }
        Err(StorageError::CaptureBlocked)
    }

    async fn prune(&self, operation: &mut PrivateOperation<'_>) -> Result<(), Error> {
        let ReceiptBody::Inline(intent) = operation.intent() else {
            return Err(Error::Conflict);
        };
        let method = retirement_method(operation.method())?;
        let (selection, reviewed) = prune_args(method, &intent["args"])?;
        if reviewed.is_some() {
            return self.manual_prune(operation, selection, reviewed).await;
        }
        let candidates = (method == Method::IncompletePreview)
            .then(|| pending_generation_scratch_ids(&self.scratch));
        operation
            .finish(async |db| preview_retirement(db, selection, candidates).await)
            .await
    }

    async fn periodic_cleanup(&mut self, store: &Store) -> Result<(), Error> {
        let now = tokio::time::Instant::now();
        if now < self.next_cleanup_sweep {
            return Ok(());
        }
        self.next_cleanup_sweep = now + Duration::from_secs(30);
        store.reconcile_private_restore_holds().await?;
        for batch in pending_generation_scratch_ids(&self.scratch).chunks(64) {
            match store.terminal_backup_create_ids(batch).await {
                Ok(terminal) => retire_terminal_scratch(&self.scratch, &terminal).await,
                Err(error) => {
                    eprintln!("private scratch sweep deferred [{error:?}]");
                    break;
                }
            }
        }
        if let Err(error) = self.cleanup.sweep(&mut self.cleanup_sweep).await {
            eprintln!("private object sweep deferred [{}]", error.code());
        }
        if let Err(error) = store
            .automatic_clear_turn(&mut self.automatic_clear_after)
            .await
        {
            eprintln!("private clear schedule deferred [{}]", error.code());
        }
        Ok(())
    }
}

fn restore_failure(code: &str) -> Terminal {
    Terminal::Failure {
        code: code.into(),
        body: None,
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
