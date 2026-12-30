use super::{MediaIntake, Work, scope};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_admission::Caller;
use checklist_store_core::Error;
use checklist_store_identity_access::{AgentAction, CommandFuture, Subject};
use checklist_store_media_authoring::Fault;
use checklist_store_media_intake::Method;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) async fn read_intake_receipt_payload(
    db: &mut PgConnection,
    subject: &Subject,
    project: &str,
    method: Method,
    command_id: &str,
    payload: Uuid,
) -> Result<Value, Error> {
    scope(db, caller(subject), project).await?;
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT payload_id FROM checklist.commands WHERE principal=$1 AND project_id=$2
         AND method=$3 AND command_id=$4 AND state='succeeded'
         AND (replay_until > clock_timestamp() OR protected_refcount > 0)",
    )
    .bind(subject.principal())
    .bind(project)
    .bind(method.name())
    .bind(command_id)
    .fetch_optional(&mut *db)
    .await?
    .flatten();
    if id != Some(payload) {
        return Err(Error::ResultExpired);
    }
    checklist_store_admission::read_receipt_payload(db, payload).await
}

pub(super) struct AdmittedWork {
    pub(super) service: MediaIntake,
    pub(super) subject: Subject,
    pub(super) method: Method,
    pub(super) project: String,
    pub(super) args: Value,
    pub(super) command_id: String,
}

impl AdmittedWork {
    pub(super) fn execute<'db>(
        &self,
        db: &'db mut PgConnection,
        proof: Option<Uuid>,
    ) -> CommandFuture<'db> {
        let (service, subject, method) = (self.service.clone(), self.subject.clone(), self.method);
        let (project, args, command_id) = (
            self.project.clone(),
            self.args.clone(),
            self.command_id.clone(),
        );
        Box::pin(async move {
            service
                .submit(
                    db,
                    caller(&subject),
                    Work {
                        method,
                        project: &project,
                        args: &args,
                        command_id: &command_id,
                    },
                    proof,
                )
                .await
        })
    }
}

pub(super) fn action(method: Method, permission: Permission) -> AgentAction {
    AgentAction {
        method: method.name(),
        capability: method.name(),
        role: "worker",
        permission,
    }
}

pub(super) fn audience(access: &str, method: Method) -> Result<Audience, Fault> {
    crate::media_audience(access, true, method.worker())
}

pub(super) fn caller(subject: &Subject) -> Caller<'_> {
    subject.caller()
}
