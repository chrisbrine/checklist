use super::receipt::{Reply, project_receipt};
use super::{Routes, bearer, reject_auth, single};
use crate::{
    base::{
        command_http::{match_command_ids, read_command_object},
        limits::{KIB, MIB},
        receipt::ReceiptKind,
    },
    identity::owner_headers,
};
use axum::{extract::Request, response::Response};
use checklist_api_base::headers::apply_if_match_revision;
use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use checklist_store_runtime::identity::Mutation;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn command(routes: Routes, method: &'static str, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let reply = Reply::new(
        routes.project,
        &parts.extensions,
        ReceiptKind::of_method(method),
    );
    let mut command_id = None;
    let result = async {
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        let token = bearer(&parts.headers)?;
        let mut args = match read_command_object(&parts.headers, body, 256 * KIB, 2 * MIB).await? {
            Ok(args) => args,
            Err((status, code)) => {
                return Ok(reply.refuse(status, (code, json!({})), None, "rejected"));
            }
        };
        let project = args.remove("project_id");
        let pid = project_id(method, project.as_ref())?;
        let body_id = args.remove("command_id");
        let body_id = body_id
            .as_ref()
            .map(|v| v.as_str().ok_or(Error::InvalidInput))
            .transpose()?;
        let head = single(&parts.headers, "checklist-command-id")?;
        let (wire, resolved) = match_command_ids(head, body_id)?;
        command_id = resolved;
        let wire = wire.ok_or(Error::AdmissionRequired)?;
        apply_if_match_revision(&parts.headers, &mut args)?;
        let signature = owner_headers(&parts.headers)?;
        let receipt = routes
            .service
            .write_project_resource(
                token,
                method,
                pid,
                &Value::Object(args),
                Mutation {
                    command_id: wire,
                    admission: single(&parts.headers, "checklist-command-admission")?,
                    signature: signature.as_ref(),
                },
            )
            .await?;
        project_receipt(&reply, receipt, true)
    }
    .await;
    result.unwrap_or_else(|error| reject_auth(&reply, error, command_id))
}

pub(super) async fn operation(routes: Routes, id: Uuid, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let reply = Reply::new(routes.project, &parts.extensions, ReceiptKind::Command);
    let result = async {
        let token = bearer(&parts.headers)?;
        let receipt = routes.service.project_operation(token, id).await?;
        project_receipt(&reply, receipt, false)
    }
    .await;
    result.unwrap_or_else(|error| reject_auth(&reply, error, None))
}

fn project_id<'a>(method: &str, project: Option<&'a Value>) -> Result<Option<&'a str>, Error> {
    let id = project
        .map(|id| {
            id.as_str()
                .filter(|s| identifier_valid(s))
                .ok_or(Error::InvalidInput)
        })
        .transpose()?;
    if (method == "project_create") != id.is_none() {
        return Err(Error::InvalidInput);
    }
    Ok(id)
}
