use crate::{
    Error,
    identity::IdentityService,
    media_decisions::MediaDecisions,
    media_intake::MediaIntake,
    project_transfer::{ObjectStageReader, ProjectTransfer},
    retention_records::Retention,
};

pub(crate) use checklist_store_operations::routing::{
    production_method, retention_method, transfer_method,
};
use uuid::Uuid;

pub struct OperationServices {
    pub intake: MediaIntake,
    pub decisions: MediaDecisions,
    pub retention: Retention,
    pub transfer: ProjectTransfer,
    pub stages: Option<ObjectStageReader>,
    pub backup_schedule: Option<super::BackupSchedule>,
}

use crate::queues::Lease;
use checklist_store_production_service::production::{self as service, OperationRunner};
impl IdentityService {
    pub async fn production_operation_turn(
        &self,
        owner: Uuid,
        services: &OperationServices,
    ) -> Result<(), Error> {
        let ordinary = service::production_operation_turn(
            &self.store.admission,
            owner,
            services.stages.is_some(),
            &Runner {
                identity: self,
                services,
            },
        )
        .await;
        let notices = crate::projects::context_notes::turn(&self.store, owner).await;
        ordinary.and(notices)
    }
}
struct Runner<'a> {
    identity: &'a IdentityService,
    services: &'a OperationServices,
}
impl OperationRunner for Runner<'_> {
    async fn run_bound_operation(&self, lease: &mut Lease) -> Result<(), Error> {
        self.identity
            .run_bound_operation(lease, Some(self.services))
            .await
    }
}
