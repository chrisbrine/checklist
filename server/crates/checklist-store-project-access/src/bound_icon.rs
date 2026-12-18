//! Bound project icon import and shared bound-operation helpers.

use crate::OperationWorkerPolicy;
use checklist_domain::identity::Audience;
use checklist_store_admission::{
    AdmissionStore, Caller, OperationRun, ReceiptBody, Scope, Terminal, TransactionWork,
    queues::Lease,
};
use checklist_store_core::{Error, Lane};
use checklist_store_identity_access::Subject;
use checklist_store_project_service::projects::{self, ProjectIcon};
use checklist_store_project_transfer::staging::{ObjectStageReader, StagedIcon};
use checklist_store_projects::{Actor, Fault};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

pub struct IconImport<'a> {
    pub store: &'a AdmissionStore,
    pub caller: Caller<'a>,
    pub scope: Scope<'a>,
    pub run: &'a OperationRun,
    pub policy: &'a OperationWorkerPolicy<'a>,
    pub project: &'a str,
}

pub async fn import_icon<A>(
    ctx: IconImport<'_>,
    stages: Option<&ObjectStageReader>,
    lease: &mut Lease,
    validate_png: fn(&[u8]) -> Option<(u32, u32)>,
    resolve_actor: A,
) -> Result<(), Error>
where
    A: for<'db> AsyncFnOnce(&'db mut PgConnection, Value) -> Result<Actor, Error>,
{
    let ReceiptBody::Inline(intent) = &ctx.run.intent else {
        return Err(Error::Conflict);
    };
    let args = &intent["args"];
    let upload = projects::icon_upload(args).map_err(|_| Error::Conflict)?;
    let authority = (ctx.caller, ctx.scope);
    let prepared = prepare(stages, authority, upload, validate_png).await;
    ctx.store.renew_job(lease).await?;
    let proof = intent["owner_proof_id"].clone();
    ctx.store
        .finish_operation(authority, ctx.run, lease, ctx.policy, async |db| {
            let prepared = async {
                let (staged, size) = prepared?;
                let incarnation = ctx.store.identity().incarnation;
                staged
                    .recheck(db, authority, incarnation, upload)
                    .await
                    .map_err(stage_fault)?;
                let actor = resolve_actor(db, proof).await?;
                Ok((staged, size, actor))
            }
            .await;
            match prepared {
                Ok((staged, size, actor)) => {
                    let (object, version, sha256) = staged.object();
                    let icon = ProjectIcon {
                        object,
                        version,
                        sha256,
                        size,
                    };
                    projects::finish_icon(db, ctx.project, args, &actor, icon).await
                }
                Err(Fault::Rule(code, body)) => Ok(terminal_failure(code, body)),
                Err(Fault::Store(error)) => Err(error),
            }
        })
        .await
}

async fn prepare(
    stages: Option<&ObjectStageReader>,
    authority: (Caller<'_>, Scope<'_>),
    upload: Uuid,
    validate_png: fn(&[u8]) -> Option<(u32, u32)>,
) -> Result<(StagedIcon, (u32, u32)), Fault> {
    let stages = stages.ok_or_else(|| Fault::code("FILE_ACCESS_REQUIRED"))?;
    let (staged, bytes) = stages
        .load_icon(authority, upload)
        .await
        .map_err(stage_fault)?;
    let size = validate_png(&bytes).ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    Ok((staged, size))
}

fn stage_fault(error: Error) -> Fault {
    match error {
        Error::NotFound => Fault::code("FILE_ACCESS_REQUIRED"),
        Error::Conflict => Fault::code("SOURCE_CHANGED"),
        error => error.into(),
    }
}

pub fn validated_png_size(bytes: &[u8], decode_icon: fn(&[u8]) -> bool) -> Option<(u32, u32)> {
    let ihdr = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")?;
    let width = u32::from_be_bytes(ihdr.get(..4)?.try_into().ok()?);
    let height = u32::from_be_bytes(ihdr.get(4..8)?.try_into().ok()?);
    ((1..=256).contains(&width)
        && (1..=256).contains(&height)
        && decode_icon(bytes)
        && static_png_chunks(bytes.get(8..)?))
    .then_some((width, height))
}

fn static_png_chunks(mut chunks: &[u8]) -> bool {
    // The media inspector validates the decoded raster. Keep animation and
    // compressed auxiliary data out of the exact bytes sent to icon renderers.
    while let Some(header) = chunks.first_chunk::<8>() {
        let size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let Some(end) = size.checked_add(12) else {
            return false;
        };
        let Some(rest) = chunks.get(end..) else {
            return false;
        };
        if !matches!(
            (&header[4..], size),
            (b"IHDR", 13)
                | (b"PLTE" | b"IDAT" | b"tRNS", _)
                | (b"gAMA", 4)
                | (b"cHRM", 32)
                | (b"pHYs", 9)
                | (b"sRGB", 1)
        ) {
            return &header[4..] == b"IEND" && size == 0 && rest.is_empty();
        }
        chunks = rest;
    }
    false
}

pub fn operation_audience(kind: &str) -> Result<Audience, Error> {
    match kind {
        "owner_device" => Ok(Audience::Owner),
        "agent_session" => Ok(Audience::Agent),
        _ => Err(Error::Unauthorized),
    }
}

pub async fn load_receipt_body<'a>(
    db: &mut PgConnection,
    body: &'a ReceiptBody,
    slot: &'a mut Value,
) -> Result<&'a Value, Error> {
    match body {
        ReceiptBody::Inline(data) => Ok(data),
        ReceiptBody::Payload(id) => {
            *slot = projects::read_receipt_payload(db, *id).await?;
            Ok(slot)
        }
    }
}

pub async fn load_snapshot_intent<'a>(
    store: &AdmissionStore,
    lane: Lane,
    body: &'a ReceiptBody,
    slot: &'a mut Value,
) -> Result<&'a Value, Error> {
    match body {
        ReceiptBody::Inline(value) => Ok(value),
        ReceiptBody::Payload(id) => {
            let (mut tx, _) = store.begin(lane).await?;
            *slot = projects::read_receipt_payload(&mut tx, *id).await?;
            tx.commit().await?;
            Ok(slot)
        }
    }
}

pub fn build_actor(
    subject: &Subject,
    key_version: i32,
    proof: Option<Uuid>,
    command_id: &str,
) -> Actor {
    Actor {
        principal: subject.principal().to_owned(),
        issuer: subject.issuer_id().to_owned(),
        generation: subject.generation(),
        key_version,
        proof,
        command_id: command_id.to_owned(),
    }
}

fn terminal_failure(code: &str, body: Value) -> TransactionWork<Terminal> {
    TransactionWork::new(Terminal::Failure {
        code: code.to_owned(),
        body: Some(ReceiptBody::Inline(body)),
    })
}
