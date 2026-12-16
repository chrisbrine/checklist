use super::{
    live_actions::{authorize_deliveries, workflow_grant},
    workflow::Preparation,
};
use checklist_store_identity::CredentialIdentity;
use checklist_store_projects::{
    Fault, ReadError,
    keys::{KeyKind, resolve_args, resolve_args_for_method, resolve_opt},
};
use serde_json::Value;
use sqlx::PgConnection;

pub async fn authorized_deliveries(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    message: &str,
    (task, triage): (Option<&str>, Option<&str>),
) -> Result<Value, ReadError> {
    authorize_deliveries(db, subject, project).await?;
    let task = resolve_opt(db, project, KeyKind::Task, "task_id", task).await?;
    let triage = resolve_opt(db, project, KeyKind::Triage, "triage_id", triage).await?;
    checklist_store_communication_service::communication::delivery_list(
        db,
        project,
        message,
        task.as_deref(),
        triage.as_deref(),
        subject,
    )
    .await
}

pub async fn authorize_and_resolve_workflow_read(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    method: &'static str,
    args: &Value,
) -> Result<(i64, Value), ReadError> {
    let (generation, _) = workflow_grant(db, subject, project, method).await?;
    Ok((generation, resolve_args(db, project, args).await?))
}

pub async fn prepare_workflow_args(
    db: &mut PgConnection,
    project: &str,
    method: &'static str,
    args: &Value,
) -> Result<(Option<Value>, Preparation), ReadError> {
    match resolve_args_for_method(db, project, method, args).await {
        Ok(resolved) => Ok((
            Some(resolved.clone()),
            Preparation::for_method(method, project, &resolved),
        )),
        Err(Fault::Rule(code, details)) => Ok((
            None,
            Preparation::for_method(method, project, args).with_resolution_rule(code, details),
        )),
        Err(Fault::Store(error)) => Err(error.into()),
    }
}
