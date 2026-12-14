//! Signed owner commands for owner-local project, attachment and source files.

mod binding;
mod input;
mod proof;
mod references;

use checklist_domain::identity::{Digest, Origin};
use checklist_store_admission::{
    CommandId, CommandOutcome, ReceiptBody, RemovalScope, Terminal, TransactionWork,
};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_identity::owner::{CommandFuture, OwnerCommand, OwnerHeaders, VerifiedOwner};
use checklist_store_projects::{Fault, workspace};
use input::Input;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

const BIND: &str = "project_workspace_bind";
const SAVE: &str = "attachment_reference_save";
const REVEAL: &str = "source_execution_reveal";
pub const COMMANDS: &[&str] = &[BIND, SAVE, REVEAL];

type Apply =
    Box<dyn for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send>;

pub type Transport<'a> = (&'a str, Option<&'a str>, Option<&'a OwnerHeaders>);

pub fn prepare<'a>(
    origin: &Origin,
    method: &'static str,
    project: &'a str,
    args: &'a Value,
    transport: Transport<'a>,
) -> Result<(OwnerCommand<'a>, Apply), Fault> {
    let (command_id, admission, signature) = transport;
    let id = command_id
        .parse::<CommandId>()
        .map_err(Error::from)?
        .as_uuid();
    let operation = Arc::new(Command::new(method, origin, project, id, admission, args)?);
    let command = OwnerCommand {
        method,
        project: Some(project),
        command_id,
        admission,
        signature,
        args,
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: false,
    };
    Ok((
        command,
        Box::new(move |db, owner| {
            let operation = operation.clone();
            Box::pin(async move { operation.apply(db, owner).await })
        }),
    ))
}

struct Command {
    method: &'static str,
    origin: String,
    project: String,
    id: Uuid,
    nonce: Option<String>,
    unsigned: Value,
    input: Input,
}

impl Command {
    fn new(
        method: &'static str,
        origin: &Origin,
        project: &str,
        id: Uuid,
        admission: Option<&str>,
        args: &Value,
    ) -> Result<Self, Fault> {
        let input = Input::parse(method, args)?;
        let mut unsigned = args.as_object().cloned().ok_or(Error::InvalidInput)?;
        unsigned.remove("machine_proof");
        Ok(Self {
            method,
            origin: origin.as_str().to_owned(),
            project: project.to_owned(),
            id,
            nonce: admission
                .and_then(|proof| proof.strip_prefix("v1."))
                .map(str::to_owned),
            unsigned: Value::Object(unsigned),
            input,
        })
    }

    async fn apply(
        &self,
        db: &mut PgConnection,
        owner: VerifiedOwner,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        let (terminal, event) = match self.execute(db, &owner).await {
            Ok((data, event)) => (Terminal::Success(ReceiptBody::Inline(data)), event),
            Err(Fault::Rule(code, details)) => (
                Terminal::Failure {
                    code: code.into(),
                    body: Some(ReceiptBody::Inline(details)),
                },
                None,
            ),
            Err(Fault::Store(error)) => return Err(error),
        };
        let mut work = TransactionWork::new(CommandOutcome::Complete(terminal));
        work.events.extend(event);
        Ok(work)
    }

    async fn execute(
        &self,
        db: &mut PgConnection,
        owner: &VerifiedOwner,
    ) -> Result<(Value, Option<EventDraft>), Fault> {
        match &self.input {
            Input::Bind(bind) => binding::bind(db, self, owner, bind).await,
            Input::Save(input) => {
                let workspace = self
                    .verify_workspace(db, owner, input.workspace_revision)
                    .await?;
                references::save(db, self, owner, input, &workspace).await
            }
            Input::Reveal(input) => {
                let workspace = self
                    .verify_workspace(db, owner, input.workspace_revision)
                    .await?;
                Ok((references::reveal(db, self, input, &workspace).await?, None))
            }
        }
    }

    async fn verify_workspace(
        &self,
        db: &mut PgConnection,
        owner: &VerifiedOwner,
        revision: i64,
    ) -> Result<workspace::Workspace, Fault> {
        let workspace = workspace::current(db, &self.project, true)
            .await?
            .ok_or_else(|| Fault::code("FILE_ACCESS_REQUIRED"))?;
        exact_revision(revision, workspace.revision)?;
        let proof = self.input.proof();
        if workspace.machine_id != proof.machine_id
            || workspace.machine_generation != proof.machine_generation
            || workspace.machine_grant_generation != proof.machine_grant_generation
        {
            return Err(Fault::code("MACHINE_PROOF_REFUSED"));
        }
        proof::verify(
            db,
            self,
            owner,
            Digest::from_slice(&workspace.root_fingerprint)?,
        )
        .await?;
        Ok(workspace)
    }

    fn event(
        &self,
        owner: &VerifiedOwner,
        entity: (&str, &str),
        kind: &str,
        revision: i64,
        payload: Value,
    ) -> EventDraft {
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(self.project.clone()),
            entity_id: Some(entity.0.to_owned()),
            actor: owner.principal().to_owned(),
            kind: kind.to_owned(),
            entity_kind: Some(entity.1.to_owned()),
            entity_revision: Some(revision),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: Some(owner.proof_id()),
            payload,
        }
    }
}

fn exact_revision(expected: i64, current: i64) -> Result<(), Fault> {
    if expected != current {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision":current}),
        ));
    }
    Ok(())
}
