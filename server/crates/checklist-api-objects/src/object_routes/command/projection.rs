use super::super::failure::{ReadSelector, transfer_unavailable_details};
use super::{Caller, Failure, Intent, Issuer, ObjectCommands, append_transfer};
use axum::http::StatusCode;
use checklist_domain::identity::identifier_valid;
use checklist_object_operations::{
    reads::{Lease, Representation},
    uploads::Upload,
};
use checklist_store_admission::{OperationState, Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_core::Error;
use serde::Deserialize;
use serde_json::{Value, json};

mod range_digest;
mod transfer_grant;

use range_digest::{attach_digest, range_digest};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetadataRead {
    attachment_id: String,
    expected_revision: Option<i64>,
    #[serde(default)]
    representation: Representation,
}

impl MetadataRead {
    fn parse(project: &str, args: Value) -> Result<Self, Failure> {
        let request: Self = serde_json::from_value(args).map_err(|_| Failure::invalid())?;
        if !identifier_valid(project)
            || !identifier_valid(&request.attachment_id)
            || request.representation != Representation::Metadata
        {
            return Err(Failure::invalid());
        }
        Ok(request)
    }
}

impl ObjectCommands {
    /// Read safe metadata without admitting a command or reserving a byte hold.
    pub async fn attachment_metadata(
        &self,
        access: &str,
        project: &str,
        args: Value,
    ) -> Result<Value, Failure> {
        let caller = Caller::from_access(&self.identity, access)
            .await
            .map_err(|failure| enrich_metadata_args_failure(failure, project, &args))?;
        let request = MetadataRead::parse(project, args)?;
        let selector = ReadSelector {
            attachment_id: &request.attachment_id,
            representation: request.representation,
            object_version: None,
            expected_revision: request.expected_revision,
            offset: None,
            length: None,
        };
        self.read_metadata(&caller, project, &request)
            .await
            .map_err(|failure| failure.with_read_context(project, &selector))
    }

    async fn read_metadata(
        &self,
        caller: &Caller<'_>,
        project: &str,
        request: &MetadataRead,
    ) -> Result<Value, Failure> {
        let issuer = caller.issuer("attachment_read", false);
        let mut db = self.begin(caller, &issuer, project).await?;
        let (attachment, _) = self
            .objects
            .attachment(&mut db, project, &issuer, &request.attachment_id)
            .await?;
        attachment.verify_revision(request.expected_revision)?;
        let mut data = serde_json::to_value(&attachment).map_err(|_| Error::Conflict)?;
        let mut wref: Option<Value> = None;
        if attachment.mode == "external_reference" {
            wref = sqlx::query_scalar(
                "SELECT details->'workspace_reference' FROM checklist.attachments WHERE project_id = $1 AND id = $2",
            )
            .bind(project).bind(&request.attachment_id)
            .fetch_optional(&mut *db).await.map_err(Error::from)?.flatten();
        }
        if let (Some(obj), Some(wref)) = (data.as_object_mut(), wref) {
            obj.insert("workspace_reference".into(), wref);
        }
        db.commit().await.map_err(Error::from)?;
        Ok(json!({"data": data}))
    }
}

fn enrich_metadata_args_failure(failure: Failure, project: &str, args: &Value) -> Failure {
    let Some(attachment_id) = args["attachment_id"]
        .as_str()
        .filter(|id| identifier_valid(id))
    else {
        return failure;
    };
    let selector = ReadSelector {
        attachment_id,
        representation: Representation::Metadata,
        object_version: None,
        expected_revision: args["expected_revision"].as_i64(),
        offset: None,
        length: None,
    };
    failure.with_read_context(project, &selector)
}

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
    let hold = data.get("read_hold_id").cloned();
    let projected = project_transfer(routes, caller, issuer, project, intent, data).await;
    let data =
        projected.map_err(|failure| unprojected(failure, receipt.command_id.clone(), hold))?;
    Ok(json!({ "data": data, "command_id": receipt.command_id, "command_outcome": "succeeded" }))
}

/// The receipt is stored, but its live projection (for example a fresh
/// transfer signature) failed. The reply is never `succeeded`. A transient
/// store, backend or fence failure is replayable: the same command ID returns
/// the stored receipt and projects it again. Any other failure is a terminal
/// refusal with its own code. A stored read hold is named so it can be released.
fn unprojected(failure: Failure, command_id: String, hold: Option<Value>) -> Failure {
    let replayable = failure.status == StatusCode::SERVICE_UNAVAILABLE;
    let mut details =
        json!({"replayable": replayable, "receipt_stored": true, "cause": failure.code});
    if let Some(hold) = hold {
        details["read_hold_id"] = hold;
    }
    let mut refusal = if replayable {
        Failure::new(failure.status, "RECEIPT_UNAVAILABLE").with_command(command_id, "unknown")
    } else {
        Failure::new(failure.status, failure.code).with_command(command_id, "rejected")
    };
    refusal.details = details;
    refusal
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
        Intent::Reserve(_) if data["staged_recovery"] == true => {
            routes
                .begin(caller, issuer, project)
                .await?
                .commit()
                .await
                .map_err(Error::from)?;
        }
        Intent::Reserve(_) => {
            let upload: Upload =
                serde_json::from_value(data.clone()).map_err(|_| Error::Conflict)?;
            let mut db = routes.begin_transfer_grant(caller, issuer, project).await?;
            let grant = routes
                .objects
                .upload_handle(&mut db, project, issuer, upload.upload_id)
                .await?;
            db.commit().await.map_err(Error::from)?;
            append_transfer(&mut data, grant);
        }
        Intent::Lease(args) => {
            data =
                project_lease(routes, caller, issuer, project, args.representation, data).await?;
        }
        Intent::Commit(..) if data["state"] != "published" => {
            return Err(Error::Conflict.into());
        }
        Intent::Commit(..)
        | Intent::Release(_)
        | Intent::Add(..)
        | Intent::Update(_)
        | Intent::Settle(..) => (),
    }
    Ok(data)
}

async fn project_lease(
    routes: &ObjectCommands,
    caller: &Caller<'_>,
    issuer: &Issuer<'_>,
    project: &str,
    representation: Representation,
    data: Value,
) -> Result<Value, Failure> {
    let mut lease: Lease = serde_json::from_value(data).map_err(|_| Error::Conflict)?;
    // Hash a partial range before the grant transaction. A failed backend read
    // then commits no grant, and a replay signs the one stored lease once.
    let digest = range_digest(routes, project, &lease).await?;
    // The grant insert takes the shared reference fence in a trigger. Queue on
    // it before the ticket and object locks, as an upload grant does.
    let mut db = routes.begin_transfer_grant(caller, issuer, project).await?;
    routes
        .objects
        .label_legacy_lease(&mut db, project, representation, &mut lease)
        .await?;
    let grant = routes
        .objects
        .read_handle(&mut db, project, issuer, &lease)
        .await?;
    let transfer = match grant {
        Ok((signed, expires, locator)) => {
            attach_digest(&mut lease, &locator, digest)?;
            Ok((signed, expires))
        }
        Err(reason) => Err(reason),
    };
    db.commit().await.map_err(Error::from)?;
    let unavailable = transfer
        .as_ref()
        .err()
        .map(|reason| transfer_unavailable_details(project, &lease, reason));
    let mut out = lease_data(lease)?;
    if let Ok(signed) = transfer {
        append_transfer(&mut out, Some(signed));
    } else if let Some(details) = unavailable {
        out["transfer_unavailable"] = details;
    }
    Ok(out)
}

/// [`project_result`] whose `RECEIPT_UNAVAILABLE` carries its explanation, so
/// the HTTP route and the MCP attachment tools send the same details (CL-622).
pub(super) async fn project_explained(
    routes: &ObjectCommands,
    caller: &Caller<'_>,
    issuer: &Issuer<'_>,
    project: &str,
    intent: &Intent,
    receipt: Receipt,
) -> Result<Value, Failure> {
    let result = project_result(routes, caller, issuer, project, intent, receipt).await;
    result.map_err(Failure::explained)
}

fn lease_data(lease: Lease) -> Result<Value, Failure> {
    let mut data = serde_json::to_value(lease).map_err(|_| Error::Conflict)?;
    let mut fields = data
        .as_object_mut()
        .ok_or(Error::Conflict)?
        .remove("attachment")
        .and_then(|value| value.as_object().cloned())
        .ok_or(Error::Conflict)?;
    fields.extend(data.as_object().ok_or(Error::Conflict)?.clone());
    Ok(Value::Object(fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_default_and_explicit_input_exclude_all_byte_selectors() {
        for args in [
            json!({"attachment_id":"fixture"}),
            json!({"attachment_id":"fixture","representation":"metadata"}),
        ] {
            assert!(MetadataRead::parse("project", args).is_ok());
        }
        for (key, value) in [
            ("representation", json!("original")),
            ("representation", json!("preview")),
            ("object_version", json!(2)),
            ("offset", json!(0)),
            ("length", json!(1)),
            ("read_hold_id", json!("hold")),
        ] {
            let mut args = json!({"attachment_id":"fixture"});
            args[key] = value;
            assert!(MetadataRead::parse("project", args).is_err(), "{key}");
        }
        assert!(MetadataRead::parse("", json!({"attachment_id":"fixture"})).is_err());
        assert!(MetadataRead::parse("project", json!({"attachment_id":""})).is_err());
    }

    #[test]
    fn lease_projection_preserves_actual_representation_exact_version_and_range() {
        for representation in ["original", "preview"] {
            let raw = json!({
                "attachment":{"id":"attachment","project_id":"project","task_id":"ticket","revision":4,
                    "name":"evidence","mode":"managed","availability":"available","size":100,"sha256":"head-hash",
                    "description":"kept metadata","keep_original":true,"unlinked":false},
                "representation":representation,"object_id":"00000000-0000-0000-0000-000000000001",
                "object_version":2,"sha256":"selected-hash","size":9,"offset":3,"length":4,"next_offset":7,
                "eof":false,"read_hold_id":"hold","read_hold_expires_at":"2030-01-01T00:00:00Z"
            });
            let lease: Lease = serde_json::from_value(raw.clone()).unwrap();
            let projected = lease_data(lease).unwrap();
            for key in [
                "representation",
                "object_id",
                "object_version",
                "sha256",
                "size",
                "offset",
                "length",
                "next_offset",
                "eof",
                "read_hold_id",
                "read_hold_expires_at",
            ] {
                assert_eq!(projected[key], raw[key], "{representation}/{key}");
            }
            assert_eq!(projected["description"], "kept metadata");
            assert_eq!(projected["id"], "attachment");
            assert!(projected.get("attachment").is_none());
        }
    }
}
