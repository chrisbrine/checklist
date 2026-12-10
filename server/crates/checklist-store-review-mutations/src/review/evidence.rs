//! Immutable evidence normalization and scoped managed-original checks.
mod kind;
mod target;

pub(super) use target::check_target;

use super::validation::{Invalid, array, array_at, coverage, exact_sha, text_at};
use super::{Result, Review, attempts, input, targets, text};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use checklist_store_review::evidence_attachment::{self, Attachment, AttachmentScope};
use checklist_store_review::manifest;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

fn invalid(error: Invalid) -> Fault {
    Fault::Rule("INVALID_INPUT", error.details())
}

fn bad(field: &str, expected: &str) -> Fault {
    invalid(Invalid::new(field, expected))
}

pub(super) async fn attachment(
    db: &mut PgConnection,
    work: &Review<'_>,
    id: &str,
    sha: &Value,
) -> Result<Attachment> {
    let scope = AttachmentScope {
        project: work.project,
        task: work.task,
        write: work.write,
    };
    evidence_attachment::attachment(db, scope, id, sha).await
}

pub(super) async fn refs(db: &mut PgConnection, work: &Review<'_>, rows: &[Value]) -> Result<bool> {
    let mut owned = false;
    for row in rows {
        checklist_store_review::helpers::check_ref_object(row)?;
        let entry = attachment(db, work, text(row, "artifact_id", 512)?, &row["sha256"]).await?;
        owned |= entry.details["author"] == work.actor.principal
            && entry.details["author_session_id"] == work.actor.issuer;
    }
    Ok(owned)
}

pub(super) async fn selected_refs(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    rows: &[Value],
) -> Result<bool> {
    let mut owned = false;
    for row in rows {
        checklist_store_review::helpers::check_ref_object(row)?;
        if row.get("source_capture_id").is_some() { check_source_ref(manifest, row)?; }
        else { owned |= refs(db, work, std::slice::from_ref(row)).await?; }
    }
    Ok(owned)
}

pub(super) fn check_source_ref(manifest: &targets::Manifest, row: &Value) -> Result<()> {
    let id = text(row, "source_capture_id", 512)?;
    let hash = exact_sha(&row["sha256"])
        .map_err(|_| bad("evidence_refs[].sha256", "64-character lowercase hex sha256"))?;
    let target = &manifest.details["evidence"]["source_capture"];
    if target["capture_id"] != id || target["sha256"] != hash || row.get("artifact_id").is_some() {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    Ok(())
}

pub(super) async fn submission(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
    attempt: &attempts::Attempt,
    contributors: &[Value],
    policy: &Value,
) -> Result<Value> {
    let mut evidence = manifest::object(args).map_err(invalid)?;
    evidence
        .as_object_mut()
        .ok_or(Error::Conflict)?
        .remove("acceptance_evidence");
    let checks = array_at(&evidence, "checks", "evidence_manifest.checks", 100).map_err(invalid)?;
    let items = input(array(&work.ticket, "acceptance", 1_000))?;
    let map =
        array_at(args, "acceptance_evidence", "acceptance_evidence", 1_000).map_err(invalid)?;
    if work.actor.proof.is_none() || args.get("acceptance_evidence").is_some() {
        let (normalized, uncovered) = coverage(items, map, checks).map_err(invalid)?;
        if !uncovered.is_empty() {
            return Err(Fault::Rule(
                "ACCEPTANCE_EVIDENCE_MISSING",
                json!({"uncovered_items":uncovered}),
            ));
        }
        verify_coverage(db, work, &evidence, &normalized, contributors).await?;
        evidence["acceptance_evidence"] = json!(normalized);
    }
    manifest::measures(&evidence).map_err(invalid)?;
    kind::normalize(db, work, &mut evidence, attempt, policy).await?;
    if evidence.get("playtest_bundle").is_some() {
        let scope = AttachmentScope {
            project: work.project,
            task: work.task,
            write: work.write,
        };
        checklist_store_review::playtest::normalize(db, scope, &work.ticket["kind"], &mut evidence)
            .await?;
    }
    let field = "evidence_manifest.artifact_refs";
    let artifacts = array_at(&evidence, "artifact_refs", field, 1_000).map_err(invalid)?;
    if evidence["kind"] == "artifact" && artifacts.is_empty() {
        return Err(Fault::stale_evidence(
            "artifact_refs_missing",
            json!({"minimum_artifact_refs":1}),
            json!({"artifact_refs":0}),
            "Attach an artifact and include its ID and digest.",
        ));
    }
    if evidence["kind"] == "decision" && !artifacts.is_empty() {
        return Err(bad(field, "empty array for kind decision"));
    }
    manifest::artifact_refs(field, artifacts).map_err(invalid)?;
    refs(db, work, artifacts).await?;
    if evidence.to_string().len() > 180_000 {
        return Err(bad("evidence_manifest", "at most 180000 bytes as JSON"));
    }
    Ok(evidence)
}

async fn verify_coverage(
    db: &mut PgConnection,
    work: &Review<'_>,
    evidence: &Value,
    map: &[Value],
    contributors: &[Value],
) -> Result<()> {
    for row in map {
        for reference in input(array(row, "evidence_refs", 100))? {
            verify_reference(db, work, evidence, reference, contributors).await?;
        }
    }
    Ok(())
}

async fn capture_record(
    db: &mut PgConnection,
    work: &Review<'_>,
    attempt: &str,
    capture: &str,
) -> Result<Value> {
    checklist_store_native::source_capture::load_record(
        db,
        checklist_store_native::source_capture::CaptureTarget {
            project: work.project,
            task: work.task,
            attempt,
            capture,
        },
        &work.archives,
        work.write,
    )
    .await
    .map_err(source_capture_fault)
}
fn source_capture_fault(error: checklist_store_projects::ReadError) -> Fault {
    match error {
        checklist_store_projects::ReadError::Rule(code, details) => Fault::Rule(code, details),
        checklist_store_projects::ReadError::Auth(error) => Fault::from(Error::from(error)),
    }
}

/// Validated report bytes for the 4A preparation phase. Only the object store
/// receives these bytes; PostgreSQL records its finalized object and digest.
pub struct Report<'a> {
    pub title: &'a str,
    pub bytes: &'a [u8],
    pub digest: Digest,
}

pub fn report_input(
    args: &Value,
) -> std::result::Result<Report<'_>, checklist_store_projects::ReadError> {
    Ok(parse_report(args)?)
}

fn parse_report(args: &Value) -> Result<Report<'_>> {
    let title = text(args, "title", 4_000)?;
    let bytes = args["body"]
        .as_str()
        .filter(|body| body.len() <= 64_000 && !body.trim().is_empty())
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?
        .as_bytes();
    Ok(Report {
        title,
        bytes,
        digest: Digest::hash(bytes),
    })
}

pub(super) async fn add_report(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    args: &Value,
    upload: Uuid,
) -> Result<Value> {
    let (attempt, request, manifest) = targets::review_claim(db, work, args, false).await?;
    let Report {
        title,
        bytes,
        digest: hash,
    } = parse_report(args)?;
    let binding = attempts::authorized(db, work.project, &work.actor)
        .await?
        .ok_or_else(|| Fault::code("HUMAN_CHANNEL_REQUIRED"))?;
    let (attachment, object, before): (String, Uuid, Value) = sqlx::query_as(
        "SELECT a.id::text,o.id,a.details FROM checklist.uploads u
           JOIN checklist.objects o ON o.id=u.object_id
           JOIN checklist.object_references r ON r.object_id=o.id AND r.ref_kind='attachment'
              AND r.representation='original' AND r.active AND r.project_id=o.project_id AND r.ticket_id=o.ticket_id
           JOIN checklist.attachments a ON a.project_id=r.project_id AND a.id=r.ref_id AND a.task_id=r.ticket_id
           JOIN checklist.installation i ON i.singleton
         WHERE u.id=$1 AND o.project_id=$2 AND o.ticket_id=$3 AND u.principal=$4
           AND u.issuer_id=$5 AND u.issuer_generation=$6 AND u.incarnation=i.incarnation
           AND u.authority_epoch=i.authority_epoch AND u.state='published' AND u.previous_object_id IS NULL
           AND o.state='available' AND o.bucket_role='managed' AND o.sha256=$7 AND o.size=$8
           AND a.sha256=o.sha256 AND a.size=o.size AND a.mode='managed' AND a.availability='available'
           AND NOT a.unlinked AND a.details->>'author'=$4
         FOR UPDATE OF a FOR SHARE OF u,o,r",
    ).bind(upload).bind(work.project).bind(work.task).bind(&work.actor.principal).bind(&work.actor.issuer)
      .bind(work.actor.generation).bind(hash.as_bytes()).bind(i64::try_from(bytes.len()).map_err(|_| Error::InvalidInput)?)
      .fetch_optional(&mut *db).await?.ok_or_else(|| Fault::stale_evidence(
          "report_upload_unavailable", json!({"upload_id":upload,"sha256":hash,"state":"published"}),
          json!({"state":"published_original_not_matched"}),
          "Upload and commit the report again for this review attempt.",
      ))?;
    if let Some(previous) = before["review_attempt_id"].as_str()
        && (previous != attempt.id
            || before["target_manifest_id"] != manifest.id
            || before["review_object_id"] != json!(object)
            || before["description"] != title)
    {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    let output = json!({"id":attachment,"artifact_id":attachment,"sha256":hash,"title":title,
        "mode":"managed","availability":"available","target_manifest_id":manifest.id});
    if before["review_attempt_id"].is_null() {
        let details = json!({"author_session_id":work.actor.issuer,"author_installation":binding.installation,
            "review_attempt_id":attempt.id,"review_request_id":request.id,"target_manifest_id":manifest.id,
            "evidence_class":"reviewer_report","review_object_id":object,"description":title});
        sqlx::query(
            "UPDATE checklist.attachments SET revision=revision+1,details=details || $4::jsonb
             WHERE project_id=$1 AND task_id=$2 AND id=$3",
        )
        .bind(work.project)
        .bind(work.task)
        .bind(&attachment)
        .bind(details)
        .execute(db)
        .await?;
        work.event("review_evidence_added", output.clone())?;
    }
    Ok(output)
}

async fn verify_reference(
    db: &mut PgConnection,
    work: &Review<'_>,
    evidence: &Value,
    reference: &Value,
    contributors: &[Value],
) -> Result<()> {
    if !matches!(
        reference["kind"].as_str(),
        Some("attachment" | "check_runner_report")
    ) {
        return Ok(());
    }
    let id = text(reference, "attachment_id", 512)?;
    let entry = attachment(db, work, id, &reference["sha256"]).await?;
    if reference["kind"] == "check_runner_report" {
        let build = text_at(
            &evidence["installed_build_id"],
            "evidence_manifest.installed_build_id",
            512,
        )
        .map_err(invalid)?;
        let unavailable = || report_mismatch(id, build, reference, "reporter_binding_unavailable");
        let session = entry.details["author_session_id"]
            .as_str()
            .ok_or_else(unavailable)?;
        let binding = attempts::binding(db, work.project, session)
            .await?
            .ok_or_else(unavailable)?;
        if reference["build_id"] != build
            || entry.details["author"] != binding.principal
            || !entry.details["description"]
                .as_str()
                .is_some_and(|d| d.contains(build))
            || attempts::contributor(
                db,
                work.project,
                None,
                &binding.principal,
                Some(session),
                &json!(contributors),
            )
            .await?
        {
            return Err(report_mismatch(
                id,
                build,
                reference,
                "build_or_provenance_not_matched",
            ));
        }
    }
    Ok(())
}

fn report_mismatch(id: &str, build: &str, reference: &Value, state: &str) -> Fault {
    Fault::stale_evidence(
        "check_runner_report_mismatch",
        json!({"build_id":build,"provenance":"independent_check_runner"}),
        json!({"attachment_id":id,"build_id":reference["build_id"].as_str(),"state":state}),
        "Use an independent check-runner report for the exact installed build.",
    )
}

async fn acceptance_attachments(
    db: &mut PgConnection,
    work: &Review<'_>,
    map: &[Value],
) -> Result<()> {
    let mut verified = BTreeSet::new();
    for row in map {
        for entry in input(array(row, "evidence_refs", 100))?
            .iter()
            .filter(|entry| {
                matches!(
                    entry["kind"].as_str(),
                    Some("attachment" | "check_runner_report")
                )
            })
        {
            let id = text(entry, "attachment_id", 512)?;
            if verified.insert((id, input(exact_sha(&entry["sha256"]))?)) {
                attachment(db, work, id, &entry["sha256"]).await?;
            }
        }
    }

    Ok(())
}
