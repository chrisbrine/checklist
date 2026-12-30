use super::*;
use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_media_authoring as media;
use checklist_store_projects::Actor;
use engine::{Fault, INTAKE, IntakeWrite};
use serde_json::json;

async fn enqueue_intake_operation(
    context: ExecutionContext<'_>,
    db: &mut PgConnection,
    caller: Caller<'_>,
    work: Work<'_>,
    proof: Option<Uuid>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let mut intent = json!({"args":work.args,"owner_proof_id":proof});
    if work.method == Method::Publish && work.args.get("selection").is_some() {
        let scope = scope(db, caller, work.project).await?;
        let auth = context.binding(caller, scope, proof)?;
        match engine::prepare_admission(db, work.project, work.args, &auth, context.cursor_key)
            .await
        {
            Ok(Some(pages)) => intent["_publication_pages"] = pages,
            Ok(None) => {}
            Err(Fault::Rule(code, details)) => {
                return Ok(TransactionWork::new(CommandOutcome::Complete(
                    Terminal::Failure {
                        code: code.into(),
                        body: Some(ReceiptBody::Inline(details)),
                    },
                )));
            }
            Err(Fault::Auth(error)) => return Err(error.into()),
        }
    }
    let intent = checklist_store_admission::body_for_storage(db, &intent).await?;
    Ok(TransactionWork::new(CommandOutcome::Queue { intent }))
}

pub async fn submit(
    context: ExecutionContext<'_>,
    db: &mut PgConnection,
    caller: Caller<'_>,
    work: Work<'_>,
    proof: Option<Uuid>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    if work.method.queued() {
        return enqueue_intake_operation(context, db, caller, work, proof).await;
    }
    let scope = scope(db, caller, work.project).await?;
    let result = apply_operation(
        context,
        db,
        OperationInput {
            method: work.method,
            scope,
            caller,
            args: work.args,
            command_id: work.command_id,
            proof,
            selection: None,
        },
    )
    .await?;
    Ok(TransactionWork {
        outcome: CommandOutcome::Complete(result.outcome),
        events: result.events,
        protected_refcount: result.protected_refcount,
        wake_jobs: result.wake_jobs,
    })
}

/// 3I dispatches here inside finish_operation, after rechecking proof, lease and removal epoch.
pub async fn apply_operation(
    context: ExecutionContext<'_>,
    db: &mut PgConnection,
    input: OperationInput<'_>,
) -> Result<TransactionWork<Terminal>, Error> {
    let OperationInput {
        method,
        scope,
        caller,
        args,
        command_id,
        proof,
        selection,
    } = input;
    let project = scope.project().ok_or(Error::InvalidInput)?;
    let auth = context.binding(caller, scope, proof)?;
    if auth.owner != proof.is_some() {
        return Err(Error::Unauthorized);
    }
    let selected = selected_rows(selection, method, project, args, command_id, &auth.binding)?;
    let result = engine::apply(
        db,
        IntakeWrite {
            method,
            project,
            args,
            auth: &auth,
            cursor_key: context.cursor_key,
            selected,
        },
    )
    .await;
    let data = match result {
        Ok(data) => data,
        Err(Fault::Rule(code, details)) => {
            return Ok(TransactionWork::new(Terminal::Failure {
                code: code.into(),
                body: Some(ReceiptBody::Inline(details)),
            }));
        }
        Err(Fault::Auth(error)) => return Err(error.into()),
    };
    let family = if method == Method::Publish {
        media::ROUND
    } else {
        INTAKE
    };
    let generation = auth.binding["generation"].as_i64().ok_or(Error::Conflict)?;
    let id = data["id"].as_str().ok_or(Error::Conflict)?;
    let revision = data["revision"].as_i64().ok_or(Error::Conflict)?;
    let actor = Actor {
        principal: auth.principal,
        issuer: auth.issuer,
        generation,
        key_version: context.key_version,
        proof,
        command_id: command_id.into(),
    };
    let event = actor.event(project, (id, family), method.name(), revision, json!({}));
    let body = checklist_store_admission::body_for_storage(db, &data).await?;
    let mut transaction = TransactionWork::new(Terminal::Success(body));
    transaction.events.push(event);
    Ok(transaction)
}

fn selected_rows<'a>(
    selection: Option<&'a PreparedSelection>,
    method: Method,
    project: &str,
    args: &Value,
    command_id: &str,
    binding: &Value,
) -> Result<Option<&'a SelectionRows>, Error> {
    let Some(prepared) = selection else {
        return Ok(None);
    };
    let digest = checklist_store_admission::CommandDigest::from_normalized(
        method.name(),
        Some(project),
        args,
    )?;
    if prepared.command != command_id || &prepared.binding != binding || prepared.intent != digest {
        return Err(Error::Conflict);
    }
    Ok(Some(&prepared.rows))
}
