use super::super::{Mcp, ToolIntent, intent_digest, request_limits::check_asset_forward_size};
use super::SourceCapture;
use super::source::{CaptureFailure, failure_reply, invalid_field, refusal};
use super::source_upload::{complete_upload, object_command, send_put, transfer_request};
use crate::commands::{BrokerBinding, Digest, Error, Session};
pub(super) use checklist_client_transport::mcp::asset_input::Asset;
#[cfg(unix)]
use checklist_client_transport::mcp::asset_input::inspect_external_ref_data;
use checklist_client_transport::{
    mcp::{
        asset_input::{ExternalRefInput, LocalInput, reservation},
        intent::intent_failure,
    },
    source::selection::lookup_failure,
};
#[cfg(unix)]
use checklist_domain::evidence_wire::client::finish_external_inspection_reply;
#[cfg(unix)]
pub(super) use checklist_domain::evidence_wire::client::is_external_ref_read;
use checklist_domain::{
    evidence_wire::client::{is_valid_tool_call_rpc, valid_published_icon},
    identity::capability_allows as allows,
};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use std::{io, sync::Arc};
use tokio::time::Instant;
use uuid::Uuid;

mod receipts;
mod resume;
#[cfg(test)]
mod resume_tests;
pub(crate) use receipts::StageReceipts;
pub(super) use receipts::other_call;

pub(super) async fn exchange(
    asset: Asset,
    (mcp, binding): (&mut Mcp, &BrokerBinding),
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    mut request: Value,
    (deadline, dispatch): (Instant, impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>),
) -> Value {
    let id = request["id"].clone();
    if !is_valid_tool_call_rpc(&request) {
        return super::rpc_error(id, -32600, "Invalid Request");
    }
    let intent = match ToolIntent::parse(&mut request["params"]) {
        Ok(intent) => intent,
        Err(error) => return failure_reply(id, intent_failure(error)),
    };
    if !binding.roles.contains("worker") || !allows(&binding.capabilities, asset.name(), true) {
        return failure_reply(id, refusal("FORBIDDEN"));
    }
    let source = match asset.require_source(&request, check.source) {
        Ok(s) => s,
        Err(e) => return failure_reply(id, e),
    };
    let Ok(basis) = intent_digest(asset.name(), &intent.logical_args) else {
        return failure_reply(
            id,
            invalid_field("arguments", "values with a canonical JSON form"),
        );
    };
    let normalized = match staged_args(
        (asset, binding),
        source.as_ref(),
        mcp,
        (intent, &request),
        (basis, deadline, check),
    )
    .await
    {
        Ok(value) => value,
        Err(reply) => return reply,
    };
    receipts::dispatch_staged(
        (mcp, check),
        (id, request, normalized),
        (basis, deadline, dispatch),
    )
    .await
}

async fn staged_args(
    (asset, binding): (Asset, &BrokerBinding),
    source: Option<&Arc<dyn SourceCapture>>,
    mcp: &Mcp,
    (intent, request): (ToolIntent, &Value),
    (basis, deadline, check): (
        Digest,
        Instant,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, Value> {
    let failure = |error| failure_reply(request["id"].clone(), error);
    let mut args = if let Some(command) = intent.prior_id {
        match mcp.stages.restore(command, basis) {
            Err(CaptureFailure::Upstream(Error::Unknown(_)))
                if matches!(asset, Asset::Attachment)
                    && !ExternalRefInput::is_external_reference(&intent.logical_args) =>
            {
                return resume::replay_attachment(
                    &mcp.session,
                    source,
                    check,
                    (request, intent, command),
                    deadline,
                )
                .await;
            }
            restored => restored.map_err(failure)?,
        }
    } else {
        let result = stage_fresh(
            (asset, binding),
            source,
            &mcp.session,
            (intent.logical_args, request),
            (deadline, check),
        )
        .await;
        match result {
            Err(CaptureFailure::Upstream(Error::Http(StatusCode::FORBIDDEN))) if check.lost => {
                return Err(failure(refusal("FILE_ACCESS_REQUIRED")));
            }
            staged => staged.map_err(failure)?,
        }
    };
    if let Some(command) = intent.arg_field {
        args["command_id"] = command;
    }
    Ok(args)
}

pub(super) async fn stage_fresh(
    (asset, binding): (Asset, &BrokerBinding),
    source: Option<&Arc<dyn SourceCapture>>,
    session: &Session,
    (logical_args, request): (serde_json::Map<String, Value>, &Value),
    (deadline, check): (
        Instant,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    if matches!(asset, Asset::Attachment) && ExternalRefInput::is_external_reference(&logical_args)
    {
        return stage_external_reference(
            binding,
            source.ok_or_else(|| refusal("FILE_ACCESS_REQUIRED"))?,
            logical_args,
            request,
            (deadline, check),
        )
        .await;
    }
    if matches!(asset, Asset::Attachment | Asset::Icon) {
        let mut args = LocalInput::new(asset, logical_args)?;
        resolve_key(&mut args, session, check).await?;
        check_forward_size(&args, asset, request)?;
        return upload(args, asset, source, session, (deadline, check)).await;
    }
    super::project_assets::stage(
        asset,
        source.ok_or_else(|| refusal("FILE_ACCESS_REQUIRED"))?,
        session,
        (logical_args, request),
        (deadline, check),
    )
    .await
}

/// Replace a ticket key by the internal ID that names a claim folder.
async fn resolve_key(
    input: &mut LocalInput,
    session: &Session,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<(), CaptureFailure> {
    let Some(ticket) = input.unresolved_ticket() else {
        return Ok(());
    };
    let ticket = check
        .send(session.ticket(&input.project, ticket))
        .await
        .map_err(lookup_failure)?;
    input.resolve_ticket(&ticket);
    Ok(())
}

async fn stage_external_reference(
    binding: &BrokerBinding,
    source: &Arc<dyn SourceCapture>,
    logical_args: serde_json::Map<String, Value>,
    request: &Value,
    (deadline, check): (
        Instant,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    let input = ExternalRefInput::new(logical_args)?;
    check.verify().await?;
    let root_fp = binding.root_fingerprint.to_string();
    let projected = input
        .stage_hash(source, (&binding.workspace_id, &root_fp), deadline)
        .await?;
    check_asset_forward_size(request, projected.clone())?;
    Ok(projected)
}

#[cfg(unix)]
pub(super) async fn inspect_external_reference(
    binding: &BrokerBinding,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    mut reply: Value,
    deadline: Instant,
) -> Value {
    let id = reply["id"].clone();
    let Some(source) = check.source.cloned() else {
        return failure_reply(id, refusal("FILE_ACCESS_REQUIRED"));
    };
    if check.verify().await.is_err() {
        return failure_reply(id, refusal("FILE_ACCESS_REQUIRED"));
    }
    let root_fp = binding.root_fingerprint.to_string();
    let data = &mut reply["result"]["structuredContent"]["data"];
    match inspect_external_ref_data(&source, (&binding.workspace_id, &root_fp), data, deadline)
        .await
    {
        Ok(()) => {
            if check.verify().await.is_err() {
                return failure_reply(id, refusal("FILE_ACCESS_REQUIRED"));
            }
            finish_external_inspection_reply(&mut reply);
            reply
        }
        Err(failure) => failure_reply(id, failure),
    }
}

fn check_forward_size(
    args: &LocalInput,
    asset: Asset,
    request: &Value,
) -> Result<(), CaptureFailure> {
    let projected = args.staged_arguments(asset, Digest::hash(b""), &Uuid::nil().to_string());
    check_asset_forward_size(request, projected)
}

async fn upload(
    mut args: LocalInput,
    asset: Asset,
    source: Option<&Arc<dyn SourceCapture>>,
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
        if !valid_published_icon(&published, &upload, &object, limit)
            || serde_json::from_value::<Digest>(published["sha256"].clone()).is_err()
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
    let path = ["v1", "projects", project, "uploads"];
    let payload = json!({"task_id": task, "kind": asset.upload_kind(), "name": name, "size": size, "sha256": digest});
    let reserved = object_command(session, &path, payload, check).await?;
    let (upload, object) = reservation(&reserved, size, digest)?;
    let request = transfer_request(session, &reserved["data"]["transfer"], size, digest, None)?
        .header(header::CONTENT_LENGTH, size)
        .body(body);
    send_put(request, "ASSET_UPLOAD_REFUSED", check).await?;
    Ok((upload.into(), object.into()))
}

#[cfg(test)]
pub(super) mod tests;
