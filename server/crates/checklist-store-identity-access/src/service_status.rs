use crate::{AgentAction, AuthError, IdentityService};
use checklist_domain::identity::{Audience, Permission, identifier_valid};
use checklist_store_communication_service::communication::{
    designation_view, service_project_reads,
};
use checklist_store_core::Error;
use checklist_store_identity_service::assembly::live_actions::live_agent_actions;
use checklist_store_projects::{Actor, resolution};
use serde_json::{Value, json};

impl IdentityService {
    pub async fn service_status(
        &self,
        access: Option<&str>,
        project: Option<&str>,
    ) -> Result<Value, AuthError> {
        let mut result = self.primary.service_diagnostics().await?;
        let Some(access) = access else {
            return Ok(result);
        };
        if project.is_some_and(|project| !identifier_valid(project)) {
            return Err(Error::InvalidInput.into());
        }
        let (mut db, subject) = self.snapshot(access, Audience::Agent, true).await?;
        let live = live_agent_actions(&mut db, subject.issuer_id(), project).await?;
        // CL-637: the same resolution that project_resolve returns. It refuses an
        // explicit project_id without live access, as live_agent_actions found none.
        let resolved = resolution::resolve(&mut db, subject.issuer_id(), project).await?;
        result["authority_epoch"] = json!(subject.authority_epoch());
        result["caller"] = resolution::caller(subject.issuer_id(), subject.generation(), &resolved);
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
