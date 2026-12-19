//! The production worker's turns that need this crate (CL-714); the lanes, wakes
//! and due times live in the production service.

use super::operations::{OperationServices, Runner};
use crate::{Error, Store, identity::IdentityService, queues::OpenJobs};
use checklist_store_production_service::production::{
    Horizon, LaneDriver, ProductionWorker, WorkerTurns,
};
use uuid::Uuid;

impl IdentityService {
    /// Run one pass of the production worker's job lanes. Returns the refusals to log.
    pub async fn job_pass(
        &self,
        lanes: &mut LaneDriver,
        owner: Uuid,
        services: &OperationServices,
    ) -> Vec<Error> {
        let turns = Runner {
            identity: self,
            services,
        };
        let worker = ProductionWorker {
            primary: &self.store.primary,
            admission: &self.store.admission,
            turns: &turns,
            owner,
            has_stages: services.stages.is_some(),
        };
        worker.pass(lanes).await
    }
}

impl WorkerTurns for Runner<'_> {
    async fn operation_turn(&self, owner: Uuid) -> Result<bool, Error> {
        self.identity
            .production_operation_turn(owner, self.services)
            .await
    }

    async fn context_notice_turn(&self, owner: Uuid) -> Result<bool, Error> {
        crate::projects::context_notes::turn(&self.identity.store, owner).await
    }

    async fn terminal_media_turn(&self, owner: Uuid) -> Result<bool, Error> {
        self.identity.store.terminal_media_turn(owner).await
    }
}

impl Horizon for Store {
    async fn open_jobs(&self, kinds: &[&str]) -> Result<Vec<OpenJobs>, Error> {
        self.admission.open_jobs(kinds).await
    }
}
