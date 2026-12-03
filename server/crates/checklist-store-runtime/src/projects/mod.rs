//! Project compatibility with verified facade composition.
use crate::{
    Error,
    admission::{CommandOutcome, Terminal, TransactionWork},
    events::EventDraft,
};
use checklist_domain::identity::Origin;
pub use checklist_store_core::lock_project_work;
use checklist_store_project_service::projects as service;
pub(crate) use checklist_store_projects::{Actor, CommandResult, Fault, ReadState, id, project};
pub use checklist_store_projects::{Read, ReadError, ResourceView};
use serde_json::Value;
pub(crate) use service::{operation_method, read, read_receipt_payload, resource_etag};
use sqlx::PgConnection;

struct Hooks;
impl service::ProjectHooks for Hooks {
    fn settings_changed(&self, args: &Value) -> Result<bool, Error> {
        let patch = crate::owner_settings_slice::SettingsPatch::from_arguments(args)?;
        Ok(patch.ticket_cleanup.is_some() || patch.work_health_settings.is_some())
    }
    fn apply_settings<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project: &'a str,
        args: &'a Value,
    ) -> service::HookFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            let patch = crate::owner_settings_slice::SettingsPatch::from_arguments(args)?;
            crate::owner_settings_slice::apply_settings_patch(db, project, &patch).await
        })
    }
    fn project_ticket<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project: &'a str,
        ticket: &'a mut Value,
        projection: service::Projection<'a>,
    ) -> service::HookFuture<'a, Result<(), Fault>> {
        Box::pin(async move {
            crate::native_handoff::project_ticket(db, project, ticket).await?;
            if projection.owner {
                let task = ticket["id"].as_str().ok_or(Error::Conflict)?.to_owned();
                ticket["owner_note_destination"] =
                    crate::communication::owner_note_destination(db, project, &task, true).await?;
                ticket["t3"] =
                    crate::agents::t3::ticket_hint(db, projection.origin, project, &task).await?;
            }
            Ok(())
        })
    }
}

pub(crate) async fn write(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    actor: &Actor,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    service::write(
        db,
        method,
        pid,
        args,
        service::Context {
            actor,
            origin: None,
            hooks: &Hooks,
        },
    )
    .await
}
pub(crate) async fn write_with_origin(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    actor: &Actor,
    t3_origin: Option<&Origin>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    service::write_with_origin(
        db,
        method,
        pid,
        args,
        service::Context {
            actor,
            origin: t3_origin,
            hooks: &Hooks,
        },
    )
    .await
}
pub(crate) async fn execute(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    actor: &Actor,
) -> Result<TransactionWork<Terminal>, Error> {
    service::execute(
        db,
        method,
        pid,
        args,
        service::Context {
            actor,
            origin: None,
            hooks: &Hooks,
        },
    )
    .await
}
pub(crate) async fn apply(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    service::apply(
        db,
        method,
        pid,
        args,
        &mut service::Effects {
            actor,
            events,
            origin: None,
            hooks: &Hooks,
        },
    )
    .await
}
pub(crate) async fn create(
    db: &mut PgConnection,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    service::create(
        db,
        args,
        &mut service::Effects {
            actor,
            events,
            origin: None,
            hooks: &Hooks,
        },
    )
    .await
}
pub(crate) async fn project_ticket(
    db: &mut PgConnection,
    project: &str,
    ticket: &mut Value,
    owner: bool,
    t3_origin: Option<&Origin>,
) -> Result<(), Fault> {
    service::project_ticket(
        db,
        project,
        ticket,
        service::Projection {
            owner,
            origin: t3_origin,
        },
        &Hooks,
    )
    .await
}
