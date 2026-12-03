use crate::{
    Error,
    admission::{CommandOutcome, ReceiptBody, Terminal},
    events::EventDraft,
    identity::VerifiedOwner,
    media_authoring::{Admission, Fault},
};
use checklist_store_media_decisions as engine;
use engine::ReworkWrite;
use serde_json::{Value, json};
use sqlx::PgConnection;

struct ReworkTask<'a> {
    auth: &'a Admission,
    command: &'a str,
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
        let actor = crate::projects::Actor {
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
        let result =
            crate::projects::execute(db, "task_create", Some(project), &args, &actor).await?;
        match result.outcome {
            Terminal::Success(ReceiptBody::Inline(task)) => {
                events.extend(result.events);
                Ok(task)
            }
            Terminal::Success(ReceiptBody::Payload(id)) => {
                events.extend(result.events);
                Ok(crate::projects::read_receipt_payload(db, id).await?)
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
        let tx = crate::communication::apply(
            db,
            "message_send",
            project,
            &json!({"task_id":task,"body":body}),
            crate::communication::Author::Owner(self.0),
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
    owner: Option<&crate::identity::VerifiedOwner>,
    events: &mut Vec<EventDraft>,
) -> Result<Value, Fault> {
    let tasks = ReworkTask {
        auth: write.auth,
        command: command_id,
    };
    let results = owner.map(OwnerResultMessage);
    checklist_store_media_service::media_decisions::effects::apply_decision_command(
        db,
        write,
        command_id,
        checklist_store_media_service::media_decisions::effects::DecisionWriters {
            tasks: &tasks,
            results: results.as_ref(),
        },
        events,
    )
    .await
}
