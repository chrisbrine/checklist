//! Operator-only backup execution. This module cannot mount an HTTP route.

use checklist_domain::{
    backup_records::{Method, RestoreSource},
    identity::Digest,
};
use checklist_objects::{
    backups::{
        CAPTURE_TIMEOUT, CaptureFiles, Captures, ExportRequest, PgDump, PgRestore,
        PortablePublisher, VerifiedRetirement, projection_spool,
    },
    cleanup::{Cleanup, Step, Sweep},
};
use checklist_store::{
    Error, Store,
    admission::{ReceiptBody, Terminal, TransactionWork},
    backup_records::{
        PruneError, RETENTION_JOB_KIND, Retirement, Selection, VerifiedRestore,
        complete_prune_member, next_prune_member, prune_args, prune_preview, stage_prune_batch,
        verify_isolated_restore,
    },
    production::PrivateOperation,
    queues::{FailureDisposition, WorkerLane},
};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

pub use checklist_objects::backups::{
    DEFAULT_BACKUP_ROOT, ExactStorage, publish_recovery_ready, take_recovery_root,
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

    pub async fn turn(&mut self, store: &Store) -> Result<bool, Error> {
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
        let Some(mut operation) = store.claim_private_operation(self.owner).await? else {
            if self.automatic_retention(store).await? {
                return Ok(true);
            }
            let scheduled = self
                .cleanup_turn(store, crate::object_retention::CLEAR_JOB)
                .await;
            let exact = self.cleanup_turn(store, "retention_bytes").await;
            return Ok(scheduled? || exact?);
        };
        let id = operation.id();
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
                self.manual_prune(&mut operation, selection, reviewed)
                    .await?;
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
            return Ok(true);
        }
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
        tokio::pin!(capture);
        let mut renewal = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(10),
            Duration::from_secs(10),
        );
        renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let result = loop {
            tokio::select! {
                result = &mut capture => break result,
                _ = renewal.tick() => operation.renew().await?,
            }
        };
        files
            .retire()
            .await
            .map_err(|_| Error::EffectRequiresReconciliation)?;
        match result {
            Ok(verified) => {
                operation
                    .finish(async move |db| {
                        crate::object_retention::finish_capture(db, id, verified).await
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
        Ok(true)
    }

    async fn restore(
        &self,
        store: &Store,
        operation: &mut PrivateOperation<'_>,
    ) -> Result<(), Error> {
        use checklist_objects::backups::Error as RecoveryError;
        let selected = match operation.begin_restore().await? {
            Ok(selected) => selected,
            Err(refusal) => return operation.finish_restore(Err(refusal)).await,
        };
        let RestoreSource::BackupId(backup) = &selected.source else {
            return Err(Error::Conflict);
        };
        let generation = Uuid::parse_str(backup).map_err(|_| Error::Conflict)?;
        let id = operation.id();
        let directory = self.scratch.join(id.to_string());
        let keep = operation.method() == "restore_create";
        let pg = match PgRestore::load(&self.scratch, &self.dump.program, &self.dump.service_file) {
            Ok(pg) => pg,
            Err(_) => {
                return operation
                    .finish_restore(Err(restore_failure("RESTORE_TARGET_UNAVAILABLE")))
                    .await;
            }
        };
        if !matches!(tokio::fs::symlink_metadata(&directory).await, Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        {
            return operation
                .finish_restore(Err(restore_failure("RESTORE_TARGET_UNAVAILABLE")))
                .await;
        }
        let restore = tokio::time::timeout(CAPTURE_TIMEOUT, async {
            let staged = self
                .captures
                .stage_recovery(id, generation, &directory)
                .await?;
            let manifest = Digest::from_slice(&staged.manifest_sha256())
                .map_err(|_| RecoveryError::Unproved)?;
            if selected
                .expected_manifest
                .is_some_and(|expected| expected != manifest)
            {
                return Err(RecoveryError::Changed);
            }
            let server = store.identity().server_id;
            let result = pg
                .restore(id, &directory.join("database.pg"), keep, async |db| {
                    verify_isolated_restore(db, &staged, &directory, server, keep.then_some(id))
                        .await
                        .map_err(|_| RecoveryError::Unproved)
                })
                .await?;
            Ok(VerifiedRestore {
                source: selected.source,
                manifest_sha256: manifest,
                result,
            })
        });
        tokio::pin!(restore);
        let mut renewal = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(10),
            Duration::from_secs(10),
        );
        renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let result = loop {
            tokio::select! {
                result = &mut restore => break result,
                _ = renewal.tick() => operation.renew().await?,
            }
        };
        let result = match result {
            Ok(Ok(verified)) => Ok(verified),
            Ok(Err(RecoveryError::Changed)) => Err(restore_failure("RESTORE_PREVIEW_CHANGED")),
            Ok(Err(_)) | Err(_) => Err(restore_failure("RESTORE_VERIFICATION_FAILED")),
        };
        if !keep || result.is_err() {
            match tokio::fs::remove_dir_all(&directory).await {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(_) => {
                    return operation
                        .finish_restore(Err(restore_failure("RESTORE_CLEANUP_FAILED")))
                        .await;
                }
            }
        }
        operation.finish_restore(result).await
    }

    async fn export(&self, operation: &mut PrivateOperation<'_>) -> Result<(), Error> {
        let ReceiptBody::Inline(intent) = operation.intent() else {
            return Err(Error::Conflict);
        };
        let request: ExportRequest =
            serde_json::from_value(intent["args"].clone()).map_err(|_| Error::InvalidInput)?;
        let generation = request.backup_id.to_string();
        let project = operation.project().ok_or(Error::Unauthorized)?;
        let source: Vec<u8> = operation
            .stage(async |db| {
                sqlx::query_scalar(
                    "SELECT manifest_sha256::bytea FROM checklist.backup_generations
                WHERE id=$1 AND state='complete' AND verified_at IS NOT NULL",
                )
                .bind(&generation)
                .fetch_optional(db)
                .await?
                .ok_or(Error::NotFound)
            })
            .await?;
        let source = source.try_into().map_err(|_| Error::RetentionUnproved)?;
        let projection = match projection_spool(&self.scratch, request.backup_id, project) {
            Ok(projection) => projection,
            Err(checklist_objects::backups::Error::Missing) => {
                return operation
                    .finish(async |_| {
                        Ok(TransactionWork::new(Terminal::Failure {
                            code: "PORTABLE_PROJECTION_REQUIRED".into(),
                            body: None,
                        }))
                    })
                    .await;
            }
            Err(_) => return Err(Error::Fenced),
        };
        let directory = self.scratch.join(operation.id().to_string());
        create_generation_dir(&directory)?;
        let spool = directory.join(format!("{}.part", Uuid::new_v4()));
        let export = self
            .portable
            .prepare(operation.id(), source, &spool, projection);
        tokio::pin!(export);
        let mut renewal = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(10),
            Duration::from_secs(10),
        );
        renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let result = loop {
            tokio::select! {
                result = &mut export => break result.map_err(|_| Error::EffectRequiresReconciliation),
                _ = renewal.tick() => operation.renew().await?,
            }
        };
        match tokio::fs::remove_file(&spool).await {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => eprintln!("private portable spool retirement deferred"),
        }
        let prepared = result?;
        operation
            .finish(async move |db| crate::object_retention::finish_export(db, &prepared).await)
            .await
    }

    async fn manual_prune(
        &self,
        operation: &mut PrivateOperation<'_>,
        selection: Selection,
        reviewed: Option<checklist_domain::identity::Digest>,
    ) -> Result<(), Error> {
        let id = operation.id();
        let result = operation
            .stage(async |db| prune_refusal(stage_prune_batch(db, id, selection, reviewed).await))
            .await?;
        if let Some(code) = result {
            return operation
                .finish(async |_| {
                    Ok(TransactionWork::new(Terminal::Failure {
                        code: code.into(),
                        body: None,
                    }))
                })
                .await;
        }
        match operation
            .stage(async |db| next_prune_member(db, id).await)
            .await?
        {
            Ok(value) => {
                operation
                    .finish(async |_| {
                        Ok(TransactionWork::new(Terminal::Success(
                            ReceiptBody::Inline(value),
                        )))
                    })
                    .await
            }
            Err(member) => {
                let (generation, proof) = self
                    .retire(member, async || operation.renew().await)
                    .await?;
                operation
                    .stage(async move |db| {
                        crate::object_retention::finish_prune(db, proof).await?;
                        complete_prune_member(db, id, generation).await
                    })
                    .await?;
                operation.yield_work().await
            }
        }
    }

    async fn automatic_retention(&self, store: &Store) -> Result<bool, Error> {
        let lane = WorkerLane {
            kind: RETENTION_JOB_KIND,
            machine_id: None,
            owner: self.owner,
        };
        let Some(mut lease) = store.claim_jobs(&lane, 1).await?.into_iter().next() else {
            return Ok(false);
        };
        let trigger = Uuid::parse_str(&lease.target_id).map_err(|_| Error::Conflict)?;
        let key = lease.worker_permit().job_id;
        let status = store
            .backup_retention_step(&lease, async |db| {
                prune_refusal(stage_prune_batch(db, key, Selection::Automatic(trigger), None).await)
            })
            .await?;
        if status.is_some() {
            store.defer_job(&lease).await?;
            return Ok(false);
        }
        match store
            .backup_retention_step(&lease, async |db| next_prune_member(db, key).await)
            .await?
        {
            Ok(value) => store.finish_backup_retention(&lease, value).await?,
            Err(member) => {
                let (generation, proof) = self
                    .retire(member, async || store.renew_job(&mut lease).await)
                    .await?;
                store
                    .backup_retention_step(&lease, async move |db| {
                        crate::object_retention::finish_prune(db, proof).await?;
                        complete_prune_member(db, key, generation).await
                    })
                    .await?;
                store.defer_job(&lease).await?;
            }
        }
        Ok(true)
    }

    async fn retire(
        &self,
        member: Retirement,
        mut renew: impl AsyncFnMut() -> Result<(), Error>,
    ) -> Result<(Uuid, VerifiedRetirement), Error> {
        let generation =
            Uuid::parse_str(&member.backup_id).map_err(|_| Error::RetentionUnproved)?;
        let effect = self.captures.retire(generation, &member.intent);
        tokio::pin!(effect);
        let mut renewal = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(10),
            Duration::from_secs(10),
        );
        renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                result = &mut effect => return result.map(|proof| (generation, proof))
                    .map_err(|_| Error::EffectRequiresReconciliation),
                _ = renewal.tick() => renew().await?,
            }
        }
    }

    async fn cleanup_turn(&self, store: &Store, kind: &str) -> Result<bool, Error> {
        let lane = WorkerLane {
            kind,
            machine_id: None,
            owner: self.owner,
        };
        let jobs = store.claim_jobs(&lane, 1).await?;
        let Some(mut lease) = jobs.into_iter().next() else {
            return Ok(false);
        };
        for _ in 0..4 {
            store.renew_job(&mut lease).await?;
            let permit = lease.worker_permit();
            let step = async {
                if kind == "retention_bytes" {
                    self.cleanup
                        .step_exact(
                            permit,
                            checklist_store::production::recheck_retention_object,
                        )
                        .await
                } else {
                    self.cleanup.step(permit).await
                }
            };
            tokio::pin!(step);
            let mut renewal = tokio::time::interval_at(
                tokio::time::Instant::now() + Duration::from_secs(10),
                Duration::from_secs(10),
            );
            renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let result = loop {
                tokio::select! {
                    result = &mut step => break result,
                    _ = renewal.tick() => store.renew_job(&mut lease).await?,
                }
            };
            match result {
                Ok(Step::Finished) => {
                    store.complete_job(&lease).await?;
                    return Ok(true);
                }
                Ok(Step::Recorded | Step::Admitted) => (),
                Err(
                    checklist_objects::cleanup::Error::Busy
                    | checklist_objects::cleanup::Error::CaptureBlocked,
                ) => break,
                Err(error) => {
                    store
                        .fail_job(&lease, error.code(), FailureDisposition::SafeRetry)
                        .await?;
                    return Ok(false);
                }
            }
        }
        store.defer_job(&lease).await?;
        Ok(true)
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
