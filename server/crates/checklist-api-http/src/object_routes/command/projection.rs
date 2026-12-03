use super::{Caller, Failure, Intent, Issuer, ObjectCommands, append_transfer};
use axum::http::StatusCode;
use checklist_object_operations::{reads::Lease, uploads::Upload};
use checklist_store_admission::{OperationState, Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_core::Error;
use serde_json::{Value, json};

pub(super) async fn project_result(
    routes: &ObjectCommands,
    caller: &Caller<'_>,
    issuer: &Issuer<'_>,
    project: &str,
    intent: &Intent,
    receipt: Receipt,
) -> Result<Value, Failure> {
    let terminal = match receipt.outcome {
        ReceiptOutcome::Terminal(terminal) => terminal,
        ReceiptOutcome::Operation(operation) => match operation.state {
            OperationState::Queued | OperationState::Running => {
                return Ok(json!({
                    "command_id": receipt.command_id, "command_outcome": "accepted",
                    "operation_id": operation.id
                }));
            }
            OperationState::Succeeded(body) => Terminal::Success(body),
            OperationState::Failed(error) => error,
            OperationState::Interrupted(interruption) => {
                use checklist_store_admission::Interruption;
                let code = match interruption {
                    Interruption::Interrupted => "OPERATION_INTERRUPTED",
                    Interruption::Restored => "OPERATION_RESTORED",
                };
                return Err(Failure::new(StatusCode::CONFLICT, code).with_command(
                    receipt.command_id,
                    if operation.outcome_unknown {
                        "unknown"
                    } else {
                        "rejected"
                    },
                ));
            }
        },
        _ => return Err(Error::Conflict.into()),
    };
    let data = terminal_data(terminal, &receipt.command_id)?;
    let projected = project_transfer(routes, caller, issuer, project, intent, data).await;
    let data = projected.map_err(|failure: Failure| {
        Failure::new(failure.status, "RECEIPT_UNAVAILABLE")
            .with_command(receipt.command_id.clone(), "succeeded")
    })?;
    Ok(json!({ "data": data, "command_id": receipt.command_id, "command_outcome": "succeeded" }))
}

fn terminal_data(terminal: Terminal, command_id: &str) -> Result<Value, Failure> {
    match terminal {
        Terminal::Success(ReceiptBody::Inline(data)) => Ok(data),
        Terminal::Failure { code, body } => {
            let status = match code.as_str() {
                "NOT_FOUND" => StatusCode::NOT_FOUND,
                "REVISION_CONFLICT" => StatusCode::PRECONDITION_FAILED,
                "OBJECT_UNAVAILABLE" => StatusCode::GONE,
                _ => StatusCode::CONFLICT,
            };
            let mut failure = Failure::new(status, code);
            if let Some(ReceiptBody::Inline(body)) = body {
                failure.status = body["status"]
                    .as_u64()
                    .and_then(|status| StatusCode::from_u16(status as u16).ok())
                    .unwrap_or(status);
                failure.details = body["details"].clone();
            }
            Err(failure.with_command(command_id.to_owned(), "rejected"))
        }
        _ => Err(Error::Conflict.into()),
    }
}

async fn project_transfer(
    routes: &ObjectCommands,
    caller: &Caller<'_>,
    issuer: &Issuer<'_>,
    project: &str,
    intent: &Intent,
    mut data: Value,
) -> Result<Value, Failure> {
    match intent {
        Intent::Reserve(_) => {
            let upload: Upload =
                serde_json::from_value(data.clone()).map_err(|_| Error::Conflict)?;
            let mut db = routes.begin(caller, issuer, project).await?;
            let grant = routes
                .objects
                .upload_handle(&mut db, project, issuer, upload.upload_id)
                .await?;
            db.commit().await.map_err(Error::from)?;
            append_transfer(&mut data, grant);
        }
        Intent::Lease(args) => {
            let mut lease: Lease = serde_json::from_value(data).map_err(|_| Error::Conflict)?;
            let mut db = routes.begin(caller, issuer, project).await?;
            routes
                .objects
                .label_legacy_lease(&mut db, project, args.representation, &mut lease)
                .await?;
            let grant = routes
                .objects
                .read_handle(&mut db, project, issuer, &lease)
                .await?;
            db.commit().await.map_err(Error::from)?;
            data = serde_json::to_value(lease).map_err(|_| Error::Conflict)?;
            let mut fields = data
                .as_object_mut()
                .expect("serialized lease object")
                .remove("attachment")
                .and_then(|value| value.as_object().cloned())
                .ok_or(Error::Conflict)?;
            fields.extend(data.as_object().expect("serialized lease object").clone());
            data = Value::Object(fields);
            append_transfer(&mut data, grant);
        }
        Intent::Commit(..) if data["state"] != "published" => {
            return Err(Error::Conflict.into());
        }
        Intent::Commit(..) | Intent::Release(_) => (),
    }
    Ok(data)
}
