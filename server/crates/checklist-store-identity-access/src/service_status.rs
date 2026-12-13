use crate::{AgentAction, AuthError, IdentityService};
use checklist_domain::identity::{Audience, Permission, identifier_valid};
use checklist_store_communication_service::communication::{native_recovery, open_route_conflicts};
use checklist_store_core::Error;
use checklist_store_identity_service::assembly::live_actions::live_agent_actions;
use checklist_store_projects::Actor;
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
        if project.is_some() && live.is_none() {
            return Err(Error::Unauthorized.into());
        }
        result["authority_epoch"] = json!(subject.authority_epoch());
        result["caller"] = json!({"session_id":subject.issuer_id(),"authorization_generation":subject.generation(),
            "project_id":null,"orchestrated_triage":null});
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
            let (recovery, diagnostics) = project_reads(&mut db, &live.project, caller, &triage).await?;
            result["native_recovery"] = recovery;
            result["host_diagnostics"] = diagnostics;
            result["caller"]["project_id"] = json!(live.project);
            result["caller"]["project_grant_generation"] = json!(live.generation);
            result["caller"]["orchestrated_triage"] = triage;
        }
        db.commit().await?;
        Ok(result)
    }
}

/// The caller's native recovery and the project's open host notices (CL-626).
async fn project_reads(
    db: &mut sqlx::PgConnection,
    project: &str,
    caller: (&str, i64),
    triage: &Value,
) -> Result<(Value, Value), Error> {
    let recovery = json!(native_recovery(db, project, caller, triage).await?);
    let conflicts = open_route_conflicts(db, project).await?;
    Ok((recovery, json!({"route_conflicts":conflicts})))
}
