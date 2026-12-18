//! Read-only submission draft assembly from current facts (`work_submit_prepare`, CL-658).
mod assemble;
mod claim;
pub(crate) mod db;
pub(crate) mod format;
#[cfg(test)]
mod tests;

use crate::validation;
use assemble::{AssembleInput, AttemptSnapshot, FreshCapture};
use checklist_domain::identity::identifier_valid;
use checklist_store_projects::{Actor, Fault, keys::{KeyKind, resolve_id}};
use claim::{check_owner_approval, extract_build_id, load_task_and_claim};
use db::{
    AttachmentRow, BlockersData, CaptureRow, CheckpointRow, ManagedOriginalRow, PriorManifestRow,
    PriorReviewRow, ReportProvenance, SOURCE_CAPTURE_FORMAT,
};
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Uuid};
use std::collections::{BTreeMap, BTreeSet};

const RECAPTURE_SOURCE: &str = "Run work_source_capture on the current attempt and ticket revision.";

/// Snapshot loaded inside the read transaction for `work_submit_prepare`.
pub struct Loaded {
    pub task_id: String, pub attempt_id: String, project: String, ticket: Value, settings: Value,
    attempt: AttemptSnapshot, capture_rows: Vec<CaptureRow>, upload_revisions: BTreeMap<Uuid, Option<i64>>,
    attachments: Vec<AttachmentRow>, managed_originals: BTreeMap<String, Vec<ManagedOriginalRow>>,
    provenance: BTreeMap<String, ReportProvenance>, checkpoint: Option<CheckpointRow>,
    prior_manifests: Vec<PriorManifestRow>, prior_reviews: Vec<PriorReviewRow>,
    blockers: BlockersData, owner_approval_verified: bool,
}

impl Loaded {
    /// Native verified source captures attached to the active implementation attempt.
    pub fn native_capture_ids(&self) -> Vec<String> {
        self.capture_rows.iter()
            .filter(|row| {
                row.state.as_deref() == Some("verified")
                    && row.parent_id.as_deref() == Some(self.attempt_id.as_str())
                    && row.details["format"] == SOURCE_CAPTURE_FORMAT
            })
            .map(|row| row.id.clone()).collect()
    }
}

/// Select native source captures of the active implementation claim for pre-read archive verification.
pub async fn source_selections(db: &mut PgConnection, project: &str, args: &Value) -> Result<Vec<(String, String, String)>, Fault> {
    let Some(raw_task) = args["task_id"].as_str().filter(|s| identifier_valid(s)) else { return Ok(Vec::new()); };
    let task_id = match resolve_id(db, project, KeyKind::Task, "task_id", raw_task).await {
        Ok(id) => id,
        Err(Fault::Rule(..)) => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let attempt_override = args["attempt_id"].as_str().filter(|s| identifier_valid(s));
    db::load_source_selections(db, project, &task_id, attempt_override).await
}

struct EvidenceFacts {
    capture_rows: Vec<CaptureRow>, upload_revisions: BTreeMap<Uuid, Option<i64>>,
    attachments: Vec<AttachmentRow>, managed_originals: BTreeMap<String, Vec<ManagedOriginalRow>>,
    provenance: BTreeMap<String, ReportProvenance>,
}

async fn load_evidence_facts(db: &mut PgConnection, project: &str, task_id: &str) -> Result<EvidenceFacts, Fault> {
    let capture_rows = db::load_captures(db, project, task_id).await?;
    let upload_revisions = db::load_capture_upload_revisions(db, project, task_id, &capture_rows).await?;
    let attachments = db::load_attachments(db, project, task_id).await?;
    let managed_originals = db::load_managed_originals(db, project, task_id, &attachments).await?;
    let contributors = db::load_contributors(db, project, task_id).await?;
    let provenance = db::load_report_provenance(db, project, task_id, &attachments, &contributors).await?;
    Ok(EvidenceFacts { capture_rows, upload_revisions, attachments, managed_originals, provenance })
}

/// Load current authoritative facts for the caller's active implementation claim.
pub async fn load(db: &mut PgConnection, project: &str, args: &Value, actor: &Actor, owner: bool) -> Result<Loaded, Fault> {
    let ctx = load_task_and_claim(db, project, args, actor, owner).await?;
    let ev = load_evidence_facts(db, project, &ctx.task_id).await?;
    let checkpoint = db::load_attempt_checkpoint(db, project, &ctx.attempt.id).await?;
    let prior_manifests = db::load_prior_manifests(db, project, &ctx.task_id).await?;
    let prior_reviews = db::load_prior_reviews(db, project, &ctx.task_id).await?;
    let blockers = db::load_blockers(db, project, &ctx.task_id, &ctx.attempt.id).await?;
    let owner_approval_verified = check_owner_approval(db, project, &ctx.ticket, owner).await?;
    Ok(Loaded {
        task_id: ctx.task_id, attempt_id: ctx.attempt.id.clone(), project: project.to_owned(),
        ticket: ctx.ticket, settings: ctx.settings, attempt: ctx.attempt,
        capture_rows: ev.capture_rows, upload_revisions: ev.upload_revisions,
        attachments: ev.attachments, managed_originals: ev.managed_originals, provenance: ev.provenance,
        checkpoint, prior_manifests, prior_reviews, blockers, owner_approval_verified,
    })
}

/// Assemble the final editable draft response after archive verification and cursor minting.
pub fn finish(loaded: &Loaded, verified_captures: &BTreeSet<String>, direction_cursor: String) -> Result<Value, Fault> {
    let input = AssembleInput {
        ticket: &loaded.ticket, settings: &loaded.settings, attempt: &loaded.attempt,
        captures: &loaded.capture_rows, upload_revisions: &loaded.upload_revisions, verified_captures,
        attachments: &loaded.attachments, managed_originals: &loaded.managed_originals,
        provenance: &loaded.provenance, checkpoint: loaded.checkpoint.as_ref(),
        prior_manifests: &loaded.prior_manifests, prior_reviews: &loaded.prior_reviews,
        owner_approval_verified: loaded.owner_approval_verified,
    };
    let assembled = assemble::assemble(&input)?;
    Ok(format::render(&loaded.project, &loaded.ticket, &loaded.attempt, &assembled, &loaded.blockers, direction_cursor))
}

fn classify_captures(input: &AssembleInput<'_>, stale: &mut Vec<Value>) -> (Vec<FreshCapture>, BTreeSet<String>) {
    let (ticket_rev, acceptance_rev) = (input.ticket["revision"].as_i64().unwrap_or(1), input.ticket["acceptance_revision"].as_i64().unwrap_or(1));
    let (mut fresh, mut archive_ids) = (Vec::new(), BTreeSet::new());
    for row in input.captures {
        if let Some(aid) = row.details["archive_attachment_id"].as_str() { archive_ids.insert(aid.to_owned()); }
        if let Some(reason) = capture_stale_reason(row, input, ticket_rev, acceptance_rev) {
            stale.push(json!({
                "kind": "source_capture", "capture_id": row.id, "attempt_id": row.parent_id,
                "state": row.state, "reason": reason, "what_to_recapture": RECAPTURE_SOURCE,
            }));
            continue;
        }
        fresh.push(FreshCapture {
            id: row.id.clone(), sha256: row.details["sha256"].as_str().unwrap_or_default().to_owned(),
            is_native: row.details["format"] == SOURCE_CAPTURE_FORMAT, created_at: row.created_at.clone(),
        });
    }
    (fresh, archive_ids)
}

fn capture_stale_reason(row: &CaptureRow, input: &AssembleInput<'_>, ticket_rev: i64, acceptance_rev: i64) -> Option<&'static str> {
    if row.state.as_deref() != Some("verified") { return Some("capture_not_verified"); }
    if row.parent_id.as_deref() != Some(input.attempt.id.as_str()) { return Some("capture_attempt_mismatch"); }
    if validation::exact_sha(&row.details["sha256"]).is_err() { return Some("capture_metadata_invalid"); }
    if row.details["format"] != SOURCE_CAPTURE_FORMAT { return None; }
    native_capture_stale_reason(row, input, ticket_rev, acceptance_rev)
}

fn native_capture_stale_reason(row: &CaptureRow, input: &AssembleInput<'_>, ticket_rev: i64, acceptance_rev: i64) -> Option<&'static str> {
    let expected = json!({
        "session_id": input.attempt.session, "authorization_generation": input.attempt.generation,
        "workspace_id": input.attempt.details["workspace_id"], "workspace_revision": input.attempt.details["workspace_revision"],
    });
    let actual = json!({
        "session_id": row.details["session_id"], "authorization_generation": row.details["authorization_generation"],
        "workspace_id": row.details["workspace_id"], "workspace_revision": row.details["workspace_revision"],
    });
    if expected != actual { return Some("capture_binding_changed"); }
    let upload_rev = row.details["archive_object_id"].as_str().and_then(|raw| Uuid::parse_str(raw).ok())
        .and_then(|id| input.upload_revisions.get(&id).copied().flatten());
    let recorded_acc = row.details["acceptance_revision"].as_i64();
    let legacy_acc = recorded_acc.is_none() && (upload_rev == Some(ticket_rev) || acceptance_rev == 1);
    if recorded_acc != Some(acceptance_rev) && !legacy_acc { return Some("acceptance_changed"); }
    if upload_rev != Some(ticket_rev) { return Some("capture_ticket_revision_changed"); }
    if !input.verified_captures.contains(&row.id) { return Some("archive_unverified"); }
    None
}
