use crate::{
    Error,
    identity::IdentityService,
    media_decisions::MediaDecisions,
    media_intake::MediaIntake,
    project_transfer::{ObjectStageReader, ProjectTransfer},
    queues::FailureDisposition,
    retention_records::Retention,
};
use checklist_domain::{project_transfer, retention_records};
use uuid::Uuid;

pub struct OperationServices {
    pub intake: MediaIntake,
    pub decisions: MediaDecisions,
    pub retention: Retention,
    pub transfer: ProjectTransfer,
    pub stages: Option<ObjectStageReader>,
}

const PROJECT_METHODS: &[&str] = &[
    "status_retire",
    "relation_import",
    "epic_delete",
    "media_type_adopt",
    "media_type_retire",
];

const PRODUCTION_METHODS: &[&str] = &[
    "task_purge_preview",
    "task_purge",
    "attachment_cleanup_preview",
    "task_archive",
    "media_intake_preview",
    "media_intake_confirm",
    "media_intake_capture",
    "media_round_publish",
    "media_round_successor",
    "media_round_delete",
];

const DELETION: &str = "media_round_delete";

const TRANSFER_METHODS: &[&str] = &[
    "import_preview",
    "import_commit",
    "import_rollback",
    "export_project",
];

pub(crate) fn production_method(method: &str) -> Option<&'static str> {
    PRODUCTION_METHODS
        .iter()
        .chain(TRANSFER_METHODS)
        .copied()
        .find(|name| *name == method)
}

pub(crate) fn retention_method(method: &str) -> Option<retention_records::Method> {
    use retention_records::Method::*;
    [PurgePreview, Purge, ArchivePreview, ArchiveWithCleanup]
        .into_iter()
        .find(|candidate| candidate.name() == method)
}

pub(crate) fn transfer_method(method: &str) -> Option<project_transfer::Method> {
    use project_transfer::Method::*;
    [Preview, Commit, Rollback, Export]
        .into_iter()
        .find(|candidate| candidate.name() == method)
}

impl IdentityService {
    pub async fn production_operation_turn(
        &self,
        owner: Uuid,
        services: &OperationServices,
    ) -> Result<(), Error> {
        let mut methods: Vec<_> = PROJECT_METHODS
            .iter()
            .chain(PRODUCTION_METHODS)
            .copied()
            .filter(|method| *method != DELETION)
            .collect();
        if services.stages.is_some() {
            methods.extend(TRANSFER_METHODS);
        }
        let (ordinary, deletion) = tokio::join!(
            self.run_operation_jobs(owner, &methods, 1, services),
            self.run_operation_jobs(owner, &[DELETION], 2, services),
        );
        ordinary.and(deletion)
    }

    async fn run_operation_jobs(
        &self,
        owner: Uuid,
        methods: &[&str],
        limit: u8,
        services: &OperationServices,
    ) -> Result<(), Error> {
        let jobs = self
            .store
            .claim_operation_jobs(owner, methods, limit)
            .await?;
        let results = futures_util::future::join_all(jobs.into_iter().map(|mut job| async move {
            self.store.renew_job(&mut job).await?;
            if let Err(error) = self.run_bound_operation(&mut job, Some(services)).await {
                if !matches!(error, Error::LeaseLost) {
                    self.store
                        .fail_job(&job, error.code(), FailureDisposition::SafeRetry)
                        .await?;
                }
                return Err(error);
            }
            Ok(())
        }))
        .await;
        results.into_iter().collect()
    }
}
