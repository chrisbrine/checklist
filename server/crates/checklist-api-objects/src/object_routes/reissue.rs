use super::{Caller, Failure, ObjectCommands, Routes, append_transfer, scalar_header};
use crate::identity::StrictJson;
use axum::{
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use checklist_domain::identity::{Permission, identifier_valid};
use checklist_object_operations::{
    uploads::Upload,
    versions::{Issuer, hash_bytes, lock_series, lock_ticket},
};
use checklist_store_admission::{CommandId, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_core::Error;
use checklist_store_runtime::identity::{AgentAction, ReceiptLocator};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const RESERVE_METHOD: &str = "upload_reserve";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selector {
    reservation_command_id: Uuid,
    object_version: i64,
    sha256: String,
}

pub(super) async fn handle(
    State(routes): State<Routes>,
    Path((project, upload)): Path<(String, Uuid)>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let result = async {
        if parts.uri.query().is_some() || !identifier_valid(&project) {
            return Err(Failure::invalid());
        }
        let caller = Caller::authenticate(&routes.commands.identity, &parts.headers).await?;
        let selector = parse(&parts.headers, body).await?;
        routes
            .commands
            .reissue(&caller, &project, upload, selector)
            .await
    }
    .await;
    routes.respond(&parts.extensions, result)
}

async fn parse(headers: &HeaderMap, body: Body) -> Result<Selector, Failure> {
    if scalar_header(headers, header::CONTENT_TYPE.as_str())?
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        != Some("application/json")
    {
        return Err(Failure::invalid());
    }
    let bytes = to_bytes(body, 1024)
        .await
        .map_err(|_| Failure::new(StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE"))?;
    let StrictJson(args) = serde_json::from_slice(&bytes).map_err(|_| Failure::invalid())?;
    let selector: Selector = serde_json::from_value(args).map_err(|_| Failure::invalid())?;
    if selector.object_version <= 0 {
        return Err(Failure::invalid());
    }
    hash_bytes(&selector.sha256)?;
    Ok(selector)
}

impl ObjectCommands {
    async fn reissue(
        &self,
        caller: &Caller<'_>,
        project: &str,
        upload: Uuid,
        selector: Selector,
    ) -> Result<Value, Failure> {
        let capability = self
            .identity
            .upload_commit_capability(project, caller.subject.issuer_id(), upload)
            .await?;
        let issuer = caller.issuer(capability, true);
        let original = self
            .reservation_receipt(caller, &issuer, project, selector.reservation_command_id)
            .await?;
        if original.upload_id != upload {
            return Err(Error::NotFound.into());
        }
        if original.object_version != selector.object_version || original.sha256 != selector.sha256
        {
            return Err(Failure::new(
                StatusCode::PRECONDITION_FAILED,
                "UPLOAD_RESERVATION_CHANGED",
            ));
        }
        let mut db = self.begin_transfer_grant(caller, &issuer, project).await?;
        lock_original(&mut db, project, &issuer, &original).await?;
        let signed = self
            .objects
            .upload_handle(&mut db, project, &issuer, original.upload_id)
            .await?
            .ok_or_else(refused)?;
        db.commit().await.map_err(Error::from)?;
        let mut data = serde_json::to_value(original).map_err(|_| Error::Conflict)?;
        append_transfer(&mut data, Some(signed));
        Ok(json!({"data":data,"reservation_command_id":selector.reservation_command_id}))
    }

    async fn reservation_receipt(
        &self,
        caller: &Caller<'_>,
        issuer: &Issuer<'_>,
        project: &str,
        command: Uuid,
    ) -> Result<Upload, Failure> {
        let wire = command.to_string();
        let id: CommandId = wire.parse()?;
        let address = self
            .identity
            .receipt_address(caller.access, ReceiptLocator::Command(id))
            .await?;
        if address.project.as_deref() != Some(project)
            || address.method != RESERVE_METHOD
            || address.operation_id.is_some()
        {
            return Err(Error::NotFound.into());
        }
        let receipt = if issuer.owner {
            self.identity
                .owner_receipt(caller.access, Some(project), &wire)
                .await?
        } else {
            let action = AgentAction {
                method: RESERVE_METHOD,
                capability: issuer.capability,
                role: "worker",
                permission: Permission::Write,
            };
            let action = caller.action(&self.identity, project, action).await?;
            self.identity
                .agent_receipt(caller.access, project, action, &wire)
                .await?
        };
        match receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) => {
                serde_json::from_value(data).map_err(|_| Error::NotFound.into())
            }
            _ => Err(Error::NotFound.into()),
        }
    }
}

async fn lock_original(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    original: &Upload,
) -> Result<(), Failure> {
    let ticket = sqlx::query_scalar::<_, Option<String>>(
        "SELECT ticket_id::text FROM checklist.objects WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(original.object_id)
    .fetch_optional(&mut *db)
    .await
    .map_err(Error::from)?
    .ok_or_else(refused)?;
    lock_ticket(db, project, ticket.as_deref()).await?;
    lock_series(db, original.object_series_id).await?;
    // The edge shares the object lock before admitting bytes. Hold it exclusively
    // through the normal eligibility check and grant write.
    sqlx::query_scalar::<_, i32>(include_str!("lock_reissued_upload.sql"))
        .bind(project)
        .bind(original.object_id)
        .bind(ticket)
        .bind(original.object_series_id)
        .bind(original.object_version)
        .bind(i64::try_from(original.size).map_err(|_| Error::Conflict)?)
        .bind(&original.sha256)
        .bind(original.upload_id)
        .bind(issuer.id)
        .bind(&original.expires_at)
        .fetch_optional(db)
        .await
        .map_err(Error::from)?
        .ok_or_else(refused)?;
    Ok(())
}

fn refused() -> Failure {
    Failure::new(StatusCode::CONFLICT, "UPLOAD_REISSUE_REFUSED")
}
