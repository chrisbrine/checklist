//! Machine-authenticated folder answers and route reports of the container host.

use super::{AuthError, IdentityService};
use checklist_container_folder::ContainerWorkspace;
use checklist_domain::identity::{Audience, Installation, RouteConflictReport};
use checklist_store_communication_service::communication::admit_route_conflict;
use checklist_store_container_folder::{Caller, answer};
use checklist_store_core::{Error, Lane};
use checklist_store_identity::broker::lock_container_project_grants;
use serde_json::Value;

impl IdentityService {
    pub async fn container_workspace(
        &self,
        access: &str,
        request: ContainerWorkspace,
    ) -> Result<Value, AuthError> {
        request.folder.root_ref().map_err(Error::from)?;
        let (mut db, state) = self.primary.begin(Lane::Write).await?;
        lock_container_project_grants(&mut db).await?;
        let machine = self
            .check_access(&mut db, access, Audience::Machine, state.authority_epoch)
            .await?;
        let identity = self.primary.identity();
        let caller = Caller {
            machine: machine.issuer_id(),
            generation: machine.generation(),
            installation: Installation {
                server_id: identity.server_id,
                incarnation: identity.incarnation,
            },
        };
        let result = answer(&mut db, caller, &request).await?;
        db.commit().await?;
        Ok(result)
    }

    pub async fn record_route_conflict(
        &self,
        access: &str,
        report: RouteConflictReport,
    ) -> Result<Value, AuthError> {
        admit_route_conflict(&self.primary, &self.credentials, access, &report).await
    }
}
