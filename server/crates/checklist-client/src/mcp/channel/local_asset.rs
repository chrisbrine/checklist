use super::super::{Mcp, ToolIntent, intent_digest, request_limits::check_asset_forward_size};
use super::SourceCapture;
use super::source::{CaptureFailure, failure_reply, refusal};
use super::source_upload::{complete_upload, object_command, send_put, transfer_request};
use crate::commands::{BrokerBinding, Digest, Error, Session};
pub(super) use checklist_client_transport::mcp::asset_input::Asset;
use checklist_client_transport::mcp::asset_input::{LocalInput, reservation};
use checklist_domain::identity::capability_allows as allows;
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use std::{io, sync::Arc};
use tokio::time::Instant;
use uuid::Uuid;

mod receipts;

pub(crate) use receipts::StageReceipts;

pub(super) async fn exchange(
    asset: Asset,
    (mcp, binding): (&mut Mcp, &BrokerBinding),
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    mut request: Value,
    (deadline, dispatch): (Instant, impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>),
) -> Value {
    let id = request["id"].clone();
    if request["jsonrpc"] != "2.0"
        || !(id.is_string() || id.is_i64() || id.is_u64())
        || request["params"]
            .get("_meta")
            .is_some_and(|meta| !meta.is_object())
    {
        return super::rpc_error(id, -32600, "Invalid Request");
    }
    let intent = match ToolIntent::parse(&mut request["params"]) {
        Ok(intent) => intent,
        Err(_) => return failure_reply(id, refusal("INVALID_INPUT")),
    };
    if !binding.roles.contains("worker") || !allows(&binding.capabilities, asset.name(), true) {
        return failure_reply(id, refusal("FORBIDDEN"));
    }
    let Some(source) = check.source else {
        return failure_reply(id, refusal("FILE_ACCESS_REQUIRED"));
    };
    let Ok(basis) = intent_digest(asset.name(), &intent.logical_args) else {
        return failure_reply(id, refusal("INVALID_INPUT"));
    };
    let stages = mcp.stages.clone();
    let normalized = match staged_args(
        asset,
        source,
        &mcp.session,
        (intent, &request),
        &stages,
        (basis, deadline, check),
    )
    .await
    {
        Ok(value) => value,
        Err(CaptureFailure::Upstream(Error::Http(StatusCode::FORBIDDEN))) if check.lost => {
            return failure_reply(id, refusal("FILE_ACCESS_REQUIRED"));
        }
        Err(error) => return failure_reply(id, error),
    };
    if check.verify().await.is_err() {
        return failure_reply(id, refusal("FILE_ACCESS_REQUIRED"));
    }
    request["params"]["arguments"] = normalized.clone();
    let announce = async |command| {
        dispatch(command).await?;
        stages.remember(command, basis, normalized);
        Ok(())
    };
    let response = mcp
        .exchange_with_dispatch(request, Some(deadline), announce, check)
        .await;
    if check.lost && response["result"]["structuredContent"]["error"]["code"] == "NOT_AUTHORIZED" {
        return failure_reply(id, refusal("FILE_ACCESS_REQUIRED"));
    }
    response
}

async fn staged_args(
    asset: Asset,
    source: &Arc<dyn SourceCapture>,
    session: &Session,
    (intent, request): (ToolIntent, &Value),
    stages: &StageReceipts,
    (basis, deadline, check): (
        Digest,
        Instant,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    let mut args = match intent.prior_id {
        Some(command) => stages.restore(command, basis)?,
        None if matches!(asset, Asset::Attachment | Asset::Icon) => {
            let args = LocalInput::new(asset, intent.logical_args)?;
            check_forward_size(&args, asset, request)?;
            upload(args, asset, source, session, (deadline, check)).await?
        }
        None => {
            super::project_assets::stage(
                asset,
                source,
                session,
                (intent.logical_args, request),
                (deadline, check),
            )
            .await?
        }
    };
    if let Some(command) = intent.arg_field {
        args["command_id"] = command;
    }
    Ok(args)
}

fn check_forward_size(
    args: &LocalInput,
    asset: Asset,
    request: &Value,
) -> Result<(), CaptureFailure> {
    let projected = args.staged_arguments(asset, Digest::hash(b""), &Uuid::nil().to_string());
    check_asset_forward_size(request, projected).map_err(|_| refusal("INVALID_INPUT"))
}

async fn upload(
    mut args: LocalInput,
    asset: Asset,
    source: &Arc<dyn SourceCapture>,
    session: &Session,
    (deadline, check): (
        Instant,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    check.verify().await?;
    let limit = asset.max_bytes();
    let (body, size, digest) = args.prepare(asset, source, deadline).await?;
    let (upload, object) = put(
        asset,
        session,
        (&args.project, args.task.as_deref(), &args.name),
        (body, size, digest),
        check,
    )
    .await?;
    if matches!(asset, Asset::Icon) {
        let published = complete_upload(session, &args.project, &upload, deadline, check).await?;
        if published["upload_id"] != upload
            || published["object_id"] != object
            || published["object_version"] != 1
            || serde_json::from_value::<Digest>(published["sha256"].clone()).is_err()
            || !published["size"]
                .as_u64()
                .is_some_and(|size| (1..=limit).contains(&size))
        {
            return Err(refusal("SOURCE_CHANGED"));
        }
    }
    Ok(args.staged_arguments(asset, digest, &upload))
}

pub(super) async fn put(
    asset: Asset,
    session: &Session,
    (project, task, name): (&str, Option<&str>, &str),
    (body, size, digest): (reqwest::Body, u64, Digest),
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<(String, String), CaptureFailure> {
    let kind = asset.upload_kind();
    let path = ["v1", "projects", project, "uploads"];
    let reserved = object_command(
        session,
        &path,
        json!({
            "task_id":task,"kind":kind,"name":name,"size":size,"sha256":digest,
        }),
        check,
    )
    .await?;
    let (upload, object) = reservation(&reserved, size, digest)?;
    let request = transfer_request(session, &reserved["data"]["transfer"], size, digest, None)?
        .header(header::CONTENT_LENGTH, size)
        .body(body);
    send_put(request, "ASSET_UPLOAD_REFUSED", check).await?;
    Ok((upload.into(), object.into()))
}

#[cfg(test)]
pub(super) mod tests;
