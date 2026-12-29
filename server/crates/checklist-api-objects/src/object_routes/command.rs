mod commit;
mod external_ref;
mod external_route;
mod intent;
mod interrupted;
mod projection;
mod staged;
mod stalled_put;
mod submission;
mod wire;
mod write;
use super::{
    AttachmentCommandFailure, Caller, Failure, ObjectCommands, Routes, append_transfer,
    failure::ReadSelector, scalar_header,
};
use crate::base::headers::owner_headers;
use axum::{
    body::Body,
    extract::Request,
    http::{Extensions, request::Parts},
    response::Response,
};
use checklist_object_operations::{
    backend::Maintenance,
    reads::Read,
    uploads::commit_proof_digest,
    versions::{Issuer, Objects},
};
use checklist_store_admission::Receipt;
use checklist_store_core::postgres::Pool;
use checklist_store_runtime::identity::{AgentAction, IdentityService, Mutation};
use commit::settle_commit;
use external_route::RouteResult;
pub(super) use intent::Action;
pub use intent::AttachmentCommand;
use intent::Intent;
use projection::project_explained;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;
use wire::command_input;
use write::{Submission, submit};

impl ObjectCommands {
    /// Submit an attachment tool through the same authority, admission and live transfer projection as the HTTP object route.
    pub async fn attachment(
        &self,
        access: &str,
        project: &str,
        command: AttachmentCommand,
        mutation: Mutation<'_>,
    ) -> Result<Value, AttachmentCommandFailure> {
        self.attachment_borrowed(access, project, &command, mutation)
            .await
    }

    pub async fn attachment_borrowed(
        &self,
        access: &str,
        project: &str,
        command: &AttachmentCommand,
        mutation: Mutation<'_>,
    ) -> Result<Value, AttachmentCommandFailure> {
        self.run_attachment(access, project, command, mutation)
            .await
            .map_err(|failure| enrich_intent_failure(failure, project, &command.intent))
    }

    async fn run_attachment(
        &self,
        access: &str,
        project: &str,
        command: &AttachmentCommand,
        mutation: Mutation<'_>,
    ) -> Result<Value, AttachmentCommandFailure> {
        let caller = Caller::from_access(&self.identity, access).await?;
        if let Some(direct) =
            external_route::try_mcp(self, &caller, project, command, &mutation).await?
        {
            return Ok(direct);
        }
        let proof_digest = mutation.admission.and_then(commit_proof_digest);
        let (receipt, agent_action) = submit(Submission {
            caller: &caller,
            identity: &self.identity,
            objects: &self.objects,
            project,
            intent: &command.intent,
            args: &command.args,
            mutation,
            proof_digest: proof_digest.clone(),
            maintenance: Some(self.objects.maintenance()),
        })
        .await?;
        let issuer = caller.issuer(command.intent.capability(), command.intent.writes());
        let receipt = settle_commit(
            self,
            &caller,
            &issuer,
            (&command.intent, project),
            (proof_digest, agent_action, None),
            receipt,
        )
        .await?;
        project_explained(self, &caller, &issuer, project, &command.intent, receipt).await
    }
}

fn enrich_intent_failure(failure: Failure, project: &str, intent: &Intent) -> Failure {
    match intent {
        Intent::Lease(read) => failure.with_read_context(project, &ReadSelector::from_read(read)),
        Intent::Commit(..) | Intent::Add(..) => {
            stalled_put::enrich_commit_failure(failure, project, intent)
        }
        _ => failure,
    }
}

#[derive(Clone, Copy)]
struct ReconcileStalledPut;

pub(super) async fn handle(routes: Routes, action: Action, request: Request) -> Response {
    let (mut parts, body) = request.into_parts();
    let commands = &routes.commands;
    let admitted = match action {
        Action::Commit(project, upload) => {
            parts.extensions.insert(ReconcileStalledPut);
            admit_commit(
                &commands.identity,
                &commands.objects,
                project,
                upload,
                &parts,
                body,
            )
            .await
            .map(|a| RouteResult::Admitted(Box::new(a)))
        }
        action => {
            admit(
                (&commands.identity, &commands.objects, Some(&commands.pool)),
                action,
                &parts,
                body,
                Some(&routes.maintenance),
            )
            .await
        }
    };
    let result = match admitted {
        Ok(RouteResult::Admitted(admitted)) => {
            respond_to_admission(&routes, &parts.extensions, *admitted).await
        }
        Ok(RouteResult::Direct(value)) => Ok(value),
        Err(error) => Err(error),
    };
    routes.respond(&parts.extensions, result)
}

async fn respond_to_admission(
    routes: &Routes,
    extensions: &Extensions,
    admitted: Admitted<'_>,
) -> Result<Value, Failure> {
    let commands = &routes.commands;
    let Admitted {
        caller,
        project,
        intent,
        proof_digest,
        agent_action,
        receipt,
    } = admitted;
    let project = project.as_str();
    let issuer = caller.issuer(intent.capability(), intent.writes());
    let receipt = settle_commit(
        commands,
        &caller,
        &issuer,
        (&intent, project),
        (
            proof_digest,
            agent_action,
            Some((routes.reserve, extensions)),
        ),
        receipt,
    )
    .await
    .map_err(|failure| enrich_intent_failure(failure, project, &intent))?;
    project_explained(commands, &caller, &issuer, project, &intent, receipt)
        .await
        .map_err(|failure| enrich_intent_failure(failure, project, &intent))
}

pub struct Admitted<'a> {
    caller: Caller<'a>,
    project: String,
    intent: Intent,
    proof_digest: Option<String>,
    agent_action: AgentAction,
    pub receipt: Receipt,
}

async fn admit<'a>(
    (identity, objects, pool): (&IdentityService, &Arc<Objects>, Option<&Pool>),
    action: Action,
    parts: &'a Parts,
    body: Body,
    maintenance: Option<&Maintenance>,
) -> Result<RouteResult<'a>, Failure> {
    let caller = Caller::authenticate(identity, &parts.headers).await?;
    let (command_wire, command, project, normalized) = command_input(&action, parts, body).await?;
    let project = project.as_str();
    let admission = scalar_header(&parts.headers, "checklist-command-admission")?;
    let signature = owner_headers(&parts.headers)?;
    let mutation = Mutation {
        command_id: &command_wire,
        admission,
        signature: signature.as_ref(),
    };
    if let Some(direct) = external_route::try_http(
        (identity, pool, &caller),
        &action,
        (project, command.as_uuid(), &normalized),
        &mutation,
    )
    .await?
    {
        return Ok(RouteResult::Direct(direct));
    }
    let intent = parse_intent(
        identity,
        &caller,
        (project, action, command.as_uuid()),
        normalized.clone(),
    )
    .await?;
    let proof_digest = admission.and_then(commit_proof_digest);
    let (receipt, agent_action) = submit(Submission {
        caller: &caller,
        identity,
        objects,
        project,
        intent: &intent,
        args: &normalized,
        mutation,
        proof_digest: proof_digest.clone(),
        maintenance,
    })
    .await
    .map_err(|failure| enrich_intent_failure(failure, project, &intent))?;
    Ok(RouteResult::Admitted(Box::new(Admitted {
        caller,
        project: project.to_owned(),
        intent,
        proof_digest,
        agent_action,
        receipt,
    })))
}

async fn parse_intent(
    identity: &IdentityService,
    caller: &Caller<'_>,
    (project, action, command): (&str, Action, Uuid),
    args: Value,
) -> Result<Intent, Failure> {
    match action {
        Action::Reserve(_) => Ok(Intent::Reserve(
            serde_json::from_value(args).map_err(|_| Failure::invalid())?,
        )),
        Action::Commit(_, upload) => {
            let issuer = caller.issuer("attachment_add", true);
            let capability = identity
                .upload_commit_capability(project, issuer.id, upload)
                .await?;
            Ok(Intent::Commit(upload, command, capability))
        }
        other => intent::parse_attachment(other, command, args),
    }
}

/// Admit an HTTP upload commit through the same signed command path used by the router.
pub async fn admit_commit<'a>(
    identity: &IdentityService,
    objects: &Arc<Objects>,
    project: String,
    upload: Uuid,
    parts: &'a Parts,
    body: Body,
) -> Result<Admitted<'a>, AttachmentCommandFailure> {
    let maintenance = parts
        .extensions
        .get::<ReconcileStalledPut>()
        .map(|_| objects.maintenance());
    match admit(
        (identity, objects, None),
        Action::Commit(project, upload),
        parts,
        body,
        maintenance,
    )
    .await?
    {
        RouteResult::Admitted(admitted) => Ok(*admitted),
        RouteResult::Direct(_) => Err(Failure::invalid()),
    }
}

#[cfg(test)]
mod attachment_command_tests {
    use super::Intent;
    use crate::object_routes::AttachmentCommand;
    use serde_json::json;

    #[test]
    fn attachment_facade_preserves_the_normalized_admission_intent() {
        let args = json!({"attachment_id":"fixture","object_version":2,"offset":7,"length":5});
        let command = AttachmentCommand::read(args.clone()).unwrap();
        assert_eq!(command.args, args);
        let Intent::Lease(read) = command.intent else {
            panic!("attachment read intent");
        };
        assert_eq!(
            (read.object_version, read.offset, read.length),
            (Some(2), Some(7), Some(5))
        );
        assert!(AttachmentCommand::read(json!({"attachment_id":"fixture"})).is_ok());
        for version in [json!(null), json!(0), json!(-1), json!(1.25), json!("2")] {
            assert!(
                AttachmentCommand::read(
                    json!({"attachment_id":"fixture","object_version":version})
                )
                .is_err()
            );
        }
        let args = json!({"read_hold_id":"fixture-hold"});
        let release = AttachmentCommand::release(args.clone()).unwrap();
        assert_eq!(release.args, args);
        assert_eq!(release.intent.method(), "attachment_read_release");
        assert!(
            AttachmentCommand::release(json!({"read_hold_id":"fixture-hold","project_id":"other"}))
                .is_err()
        );
    }
}
