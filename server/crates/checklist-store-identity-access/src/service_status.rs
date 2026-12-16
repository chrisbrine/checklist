use crate::{AgentAction, AuthError, IdentityService};
use checklist_domain::identity::{Audience, Permission, identifier_valid};
use checklist_store_communication_service::communication::{
    designation_view, service_project_reads,
};
use checklist_store_core::Error;
use checklist_store_projects::{Actor, resolution};
use serde_json::{Value, json};

impl IdentityService {
    pub async fn service_status(
        &self,
        access: Option<&str>,
        project: Option<&str>,
    ) -> Result<Value, AuthError> {
        let Some(access) = access else {
            return Ok(self.primary.service_diagnostics().await?);
        };
        if project.is_some_and(|project| !identifier_valid(project)) {
            return Err(Error::InvalidInput.into());
        }
        let (mut db, subject) = self.snapshot(access, Audience::Agent, true).await?;
        let mut result = self
            .primary
            .service_diagnostics_in_tx(&mut db, subject.authority_epoch())
            .await?;
        // CL-637: one broker_project_access pass supplies both project resolution and live actions.
        let loaded = resolution::load_with_actions(&mut db, subject.issuer_id(), project).await?;
        let target = project.or(loaded.primary_project.as_deref());
        let live = target.and_then(|id| loaded.actions.into_iter().find(|row| row.project == id));
        result["caller"] =
            resolution::caller(subject.issuer_id(), subject.generation(), &loaded.resolution);
        // CL-532: a designation's methods reach every project, beside the resolution.
        result["caller"]["checklist_orchestrator"] =
            designation_view(&mut db, subject.issuer_id(), subject.generation()).await?;
        result["native_recovery"] = json!([]);
        if let Some(live) = live {
            let actor = Actor {
                principal: subject.principal().to_owned(),
                issuer: subject.issuer_id().to_owned(),
                generation: subject.generation(),
                key_version: self.key_version,
                proof: None,
                command_id: String::new(),
            };
            let can_resume = live.permits(AgentAction {
                method: "triage_orchestrate",
                capability: "triage_orchestrate",
                role: "orchestrator",
                permission: Permission::Write,
            });
            let triage = checklist_store_triage::caller_orchestration(
                &mut db,
                &live.project,
                &actor,
                can_resume,
            )
            .await?;
            let caller = (subject.issuer_id(), subject.generation());
            (result["native_recovery"], result["host_diagnostics"]) =
                service_project_reads(&mut db, &live.project, caller, &triage).await?;
            result["caller"]["orchestrated_triage"] = triage;
        }
        db.commit().await?;
        Ok(result)
    }
}
