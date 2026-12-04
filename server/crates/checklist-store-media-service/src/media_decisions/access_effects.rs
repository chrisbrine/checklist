use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal};
use checklist_store_communication_service::communication;
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_identity_access::VerifiedOwner;
use checklist_store_media_authoring::{Admission, Fault};
use checklist_store_media_decisions as engine;
use checklist_store_project_service::projects::{self, Context, ProjectHooks};
use checklist_store_projects::Actor;
use engine::ReworkWrite;
use serde_json::{Value, json};
use sqlx::PgConnection;

struct ReworkTask<'a> {
    auth: &'a Admission,
    command: &'a str,
    hooks: &'a dyn ProjectHooks,
}

impl engine::TaskCreation for ReworkTask<'_> {
    async fn create(
        &self,
        db: &mut PgConnection,
        project: &str,
        args: Value,
        events: &mut Vec<EventDraft>,
    ) -> Result<Value, Fault> {
        let auth = self.auth;
        let actor = Actor {
            principal: auth.principal.clone(),
            issuer: auth.issuer.clone(),
            proof: auth.proof,
            generation: auth.binding["generation"].as_i64().ok_or(Error::Conflict)?,
            key_version: i32::try_from(
                auth.binding["key_version"]
                    .as_i64()
                    .ok_or(Error::Conflict)?,
            )
            .map_err(|_| Error::Conflict)?,
            command_id: self.command.into(),
        };
        let result = projects::execute(
            db,
            "task_create",
            Some(project),
            &args,
            Context {
                actor: &actor,
                origin: None,
                hooks: self.hooks,
            },
        )
        .await?;
        match result.outcome {
            Terminal::Success(ReceiptBody::Inline(task)) => {
                events.extend(result.events);
                Ok(task)
            }
            Terminal::Success(ReceiptBody::Payload(id)) => {
                events.extend(result.events);
                Ok(checklist_store_admission::read_receipt_payload(db, id).await?)
            }
            Terminal::Failure { .. } => Err(Fault::rule("MEDIA_CAPTURE_INCOMPLETE")),
        }
    }
}

struct OwnerResultMessage<'a>(&'a VerifiedOwner);

impl engine::ResultMessage for OwnerResultMessage<'_> {
    async fn append(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
        body: &str,
        events: &mut Vec<EventDraft>,
    ) -> Result<Value, Fault> {
        let tx = communication::apply_with_approval(
            db,
            "message_send",
            project,
            &json!({"task_id":task,"body":body}),
            communication::Author::Owner(self.0),
            None,
        )
        .await?;
        let CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(message))) = tx.outcome
        else {
            return Err(Error::InvalidInput.into());
        };
        events.extend(tx.events);
        Ok(message)
    }
}

pub(super) async fn apply_decision_command(
    db: &mut PgConnection,
    write: ReworkWrite<'_>,
    command_id: &str,
    owner: Option<&VerifiedOwner>,
    hooks: &dyn ProjectHooks,
    events: &mut Vec<EventDraft>,
) -> Result<Value, Fault> {
    let tasks = ReworkTask {
        auth: write.auth,
        command: command_id,
        hooks,
    };
    let results = owner.map(OwnerResultMessage);
    super::effects::apply_decision_command(
        db,
        write,
        command_id,
        super::effects::DecisionWriters {
            tasks: &tasks,
            results: results.as_ref(),
        },
        events,
    )
    .await
}
