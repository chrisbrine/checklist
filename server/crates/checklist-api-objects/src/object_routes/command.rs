mod commit;
mod external_ref;
mod external_route;
mod interrupted;
mod projection;
mod staged;
mod stalled_put;
mod submission;
mod wire;
mod write;
use super::{
    AttachmentCommandFailure, Caller, Failure, ObjectCommands, Routes, append_transfer,
    failure::ReadSelector, missing::Settlement, scalar_header,
};
use crate::base::headers::owner_headers;
use axum::{body::Body, extract::Request, http::{Extensions, request::Parts}, response::Response};
use checklist_object_operations::{
    backend::Maintenance, reads::Read, uploads::{Reserve, commit_proof_digest},
    versions::{Issuer, Objects, attachment_changes::Update},
};
use checklist_store_admission::Receipt;
use checklist_store_core::postgres::Pool;
use checklist_store_runtime::identity::{AgentAction, IdentityService, Mutation};
use commit::settle_commit;
use external_route::RouteResult;
use projection::project_explained;
use serde::Deserialize;
use serde_json::Value;
use staged::Add;
use std::sync::Arc;
use uuid::Uuid;
use wire::command_input;
use write::{Submission, submit};

pub(super) enum Action {
    Reserve(String),
    Commit(String, Uuid),
    Read,
    Release,
    Add,
    Update,
    SettleOriginal,
    SettleStorage,
}

#[derive(Clone)]
enum Intent {
    Reserve(Reserve),
    Commit(Uuid, Uuid, &'static str),
    Lease(Read),
    Release(Release),
    Add(Uuid, Add),
    Update(Update),
    Settle(Settlement, bool),
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    read_hold_id: String,
}

impl Intent {
    fn method(&self) -> &'static str {
        match self {
            Self::Reserve(_) => "upload_reserve",
            Self::Commit(..) => "upload_commit",
            Self::Lease(_) => "attachment_read",
            Self::Release(_) => "attachment_read_release",
            Self::Add(..) => "attachment_add",
            Self::Update(_) => "attachment_update",
            Self::Settle(_, true) => "attachment_missing_settle",
            Self::Settle(_, false) => "storage_missing_settle",
        }
    }

    fn capability(&self) -> &'static str {
        use checklist_object_operations::versions::Kind;
        match self {
            Self::Reserve(r) if r.kind == Kind::ProjectImport => "import_preview",
            Self::Reserve(r) if r.kind == Kind::ProjectIcon => "project_icon_import",
            Self::Reserve(_) => "attachment_add",
            Self::Commit(_, _, capability) => capability,
            _ => self.method(),
        }
    }

    fn writes(&self) -> bool {
        !matches!(self, Self::Lease(_))
    }
}

/// A validated attachment intent with its original command digest input.
pub struct AttachmentCommand {
    intent: Intent,
    args: Value,
    external_add: Option<(Uuid, external_ref::Add)>,
}

impl AttachmentCommand {
    fn new(intent: Intent, args: Value) -> Self {
        Self { intent, args, external_add: None }
    }

    pub fn add(args: Value, command: Uuid) -> Result<Self, AttachmentCommandFailure> {
        if args["mode"] == "external_reference" {
            let ext = external_ref::Add::parse(args.clone())?;
            return Ok(Self {
                intent: Intent::Add(command, Add::placeholder(ext.task_id.clone())),
                args,
                external_add: Some((command, ext)),
            });
        }
        Ok(Self::new(Intent::Add(command, Add::parse(args.clone())?), args))
    }

    pub fn update(args: Value) -> Result<Self, AttachmentCommandFailure> {
        Ok(Self::new(Intent::Update(Update::parse(args.clone())?), args))
    }

    pub fn settle_original(args: Value) -> Result<Self, AttachmentCommandFailure> {
        Self::missing_settlement(args, true)
    }

    pub fn settle_storage(args: Value) -> Result<Self, AttachmentCommandFailure> {
        Self::missing_settlement(args, false)
    }

    fn missing_settlement(args: Value, original: bool) -> Result<Self, AttachmentCommandFailure> {
        Ok(Self::new(Intent::Settle(Settlement::parse(args.clone(), original)?, original), args))
    }

    pub fn read(args: Value) -> Result<Self, AttachmentCommandFailure> {
        let request: Read = serde_json::from_value(args.clone()).map_err(|_| Failure::invalid())?;
        if args.get("object_version").is_some() && request.object_version.is_none_or(|v| v <= 0) {
            return Err(Failure::invalid());
        }
        Ok(Self::new(Intent::Lease(request), args))
    }

    /// Apply broker read mode (whole-object streaming or bounded initial range) without changing the arguments digest.
    pub fn apply_read_mode(mut self, bounded: bool, stream_whole: bool) -> Self {
        if let Intent::Lease(read) = &mut self.intent
            && self.args.get("offset").is_none() && self.args.get("length").is_none()
        {
            wire::set_broker_read_mode(read, bounded, stream_whole);
        }
        self
    }

    pub fn release(args: Value) -> Result<Self, AttachmentCommandFailure> {
        let release: Release = serde_json::from_value(args.clone()).map_err(|_| Failure::invalid())?;
        Ok(Self::new(Intent::Release(release), args))
    }
}

impl ObjectCommands {
    /// Submit an attachment tool through the same authority, admission and live transfer projection as the HTTP object route.
    pub async fn attachment(
        &self, access: &str, project: &str, command: AttachmentCommand, mutation: Mutation<'_>,
    ) -> Result<Value, AttachmentCommandFailure> {
        self.run_attachment(access, project, &command, mutation)
            .await
            .map_err(|failure| enrich_intent_failure(failure, project, &command.intent))
    }

    async fn run_attachment(
        &self, access: &str, project: &str, command: &AttachmentCommand, mutation: Mutation<'_>,
    ) -> Result<Value, AttachmentCommandFailure> {
        let caller = Caller::from_access(&self.identity, access).await?;
        if let Some(direct) = external_route::try_mcp(self, &caller, project, command, &mutation).await? {
            return Ok(direct);
        }
        let proof_digest = mutation.admission.and_then(commit_proof_digest);
        let (receipt, agent_action) = submit(Submission {
            caller: &caller, identity: &self.identity, objects: &self.objects,
            project, intent: &command.intent, args: &command.args,
            mutation, proof_digest: proof_digest.clone(), maintenance: Some(self.objects.maintenance()),
        }).await?;
        let issuer = caller.issuer(command.intent.capability(), command.intent.writes());
        let receipt = settle_commit(
            self, &caller, &issuer, (&command.intent, project), (proof_digest, agent_action, None), receipt,
        ).await?;
        project_explained(self, &caller, &issuer, project, &command.intent, receipt).await
    }
}

fn enrich_intent_failure(failure: Failure, project: &str, intent: &Intent) -> Failure {
    match intent {
        Intent::Lease(read) => failure.with_read_context(project, &ReadSelector::from_read(read)),
        Intent::Commit(..) | Intent::Add(..) => stalled_put::enrich_commit_failure(failure, project, intent),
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
            admit_commit(&commands.identity, &commands.objects, project, upload, &parts, body)
                .await
                .map(|a| RouteResult::Admitted(Box::new(a)))
        }
        action => admit(
            (&commands.identity, &commands.objects, Some(&commands.pool)),
            action, &parts, body, Some(&routes.maintenance),
        ).await,
    };
    let result = match admitted {
        Ok(RouteResult::Admitted(admitted)) => respond_to_admission(&routes, &parts.extensions, *admitted).await,
        Ok(RouteResult::Direct(value)) => Ok(value),
        Err(error) => Err(error),
    };
    routes.respond(&parts.extensions, result)
}

async fn respond_to_admission(
    routes: &Routes, extensions: &Extensions, admitted: Admitted<'_>,
) -> Result<Value, Failure> {
    let commands = &routes.commands;
    let Admitted { caller, project, intent, proof_digest, agent_action, receipt } = admitted;
    let project = project.as_str();
    let issuer = caller.issuer(intent.capability(), intent.writes());
    let receipt = settle_commit(
        commands, &caller, &issuer, (&intent, project),
        (proof_digest, agent_action, Some((routes.reserve, extensions))), receipt,
    )
    .await
    .map_err(|failure| enrich_intent_failure(failure, project, &intent))?;
    project_explained(commands, &caller, &issuer, project, &intent, receipt)
        .await
        .map_err(|failure| enrich_intent_failure(failure, project, &intent))
}

pub struct Admitted<'a> {
    caller: Caller<'a>, project: String, intent: Intent,
    proof_digest: Option<String>, agent_action: AgentAction, pub receipt: Receipt,
}

async fn admit<'a>(
    (identity, objects, pool): (&IdentityService, &Arc<Objects>, Option<&Pool>),
    action: Action, parts: &'a Parts, body: Body, maintenance: Option<&Maintenance>,
) -> Result<RouteResult<'a>, Failure> {
    let caller = Caller::authenticate(identity, &parts.headers).await?;
    let (command_wire, command, project, normalized) = command_input(&action, parts, body).await?;
    let project = project.as_str();
    let admission = scalar_header(&parts.headers, "checklist-command-admission")?;
    let signature = owner_headers(&parts.headers)?;
    let mutation = Mutation { command_id: &command_wire, admission, signature: signature.as_ref() };
    if let Some(direct) = external_route::try_http(
        (identity, pool, &caller), &action, (project, command.as_uuid(), &normalized), &mutation,
    ).await? {
        return Ok(RouteResult::Direct(direct));
    }
    let intent = parse_intent(identity, &caller, (project, action, command.as_uuid()), normalized.clone()).await?;
    let proof_digest = admission.and_then(commit_proof_digest);
    let (receipt, agent_action) = submit(Submission {
        caller: &caller, identity, objects, project, intent: &intent, args: &normalized,
        mutation, proof_digest: proof_digest.clone(), maintenance,
    }).await.map_err(|failure| enrich_intent_failure(failure, project, &intent))?;
    Ok(RouteResult::Admitted(Box::new(Admitted {
        caller, project: project.to_owned(), intent, proof_digest, agent_action, receipt,
    })))
}

async fn parse_intent(
    identity: &IdentityService, caller: &Caller<'_>,
    (project, action, command): (&str, Action, Uuid), args: Value,
) -> Result<Intent, Failure> {
    match action {
        Action::Reserve(_) => Ok(Intent::Reserve(serde_json::from_value(args).map_err(|_| Failure::invalid())?)),
        Action::Commit(_, upload) => {
            let issuer = caller.issuer("attachment_add", true);
            let capability = identity.upload_commit_capability(project, issuer.id, upload).await?;
            Ok(Intent::Commit(upload, command, capability))
        }
        other => parse_attachment_intent(other, command, args),
    }
}

fn parse_attachment_intent(action: Action, command: Uuid, args: Value) -> Result<Intent, Failure> {
    let cmd = match action {
        Action::Read => AttachmentCommand::read(args),
        Action::Release => AttachmentCommand::release(args),
        Action::Add => AttachmentCommand::add(args, command),
        Action::Update => AttachmentCommand::update(args),
        Action::SettleOriginal => AttachmentCommand::settle_original(args),
        Action::SettleStorage => AttachmentCommand::settle_storage(args),
        Action::Reserve(_) | Action::Commit(_, _) => Err(Failure::invalid()),
    }?;
    Ok(cmd.intent)
}

/// Admit an HTTP upload commit through the same signed command path used by the router.
pub async fn admit_commit<'a>(
    identity: &IdentityService, objects: &Arc<Objects>, project: String,
    upload: Uuid, parts: &'a Parts, body: Body,
) -> Result<Admitted<'a>, AttachmentCommandFailure> {
    let maintenance = parts.extensions.get::<ReconcileStalledPut>().map(|_| objects.maintenance());
    match admit((identity, objects, None), Action::Commit(project, upload), parts, body, maintenance).await? {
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
