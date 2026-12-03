//! Immutable evidence normalization and scoped managed-original checks.

use super::validation::{array, coverage, exact_sha};
use super::{Result, Review, attempts, input, targets, text};
use crate::{
    Error,
    projects::{Fault, new_id},
};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub(super) struct Attachment {
    pub details: Value,
}

pub(super) async fn attachment(
    db: &mut PgConnection,
    work: &Review<'_>,
    id: &str,
    sha: &Value,
) -> Result<Attachment> {
    let hash = input(exact_sha(sha))?;
    let objects_lock = if work.write { " FOR SHARE OF o,r" } else { "" };
    let attachment_lock = if work.write { " FOR SHARE OF a" } else { "" };
    let query = format!(
        "SELECT a.details FROM checklist.attachments a WHERE a.project_id=$1 AND a.task_id=$2 AND a.id=$3
          AND a.mode='managed' AND a.availability='available' AND NOT a.unlinked AND encode(a.sha256,'hex')=$4
          AND EXISTS(SELECT 1 FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
              WHERE r.project_id=a.project_id AND r.ticket_id=a.task_id AND r.ref_kind='attachment'
                AND r.ref_id=a.id AND r.representation='original' AND r.active
                AND o.project_id=a.project_id AND o.ticket_id=a.task_id AND o.bucket_role='managed'
                AND o.state='available' AND o.sha256=a.sha256 AND o.size=a.size
                AND (a.details->>'review_object_id' IS NULL OR a.details->>'review_object_id'=o.id::text){objects_lock})
          {attachment_lock}",
    );
    sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(work.project)
        .bind(work.task)
        .bind(id)
        .bind(hash)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| Fault::code("EVIDENCE_STALE"))
}

pub(super) async fn refs(db: &mut PgConnection, work: &Review<'_>, rows: &[Value]) -> Result<bool> {
    let mut owned = false;
    for row in rows {
        let id = text(row, "artifact_id", 512)?;
        let entry = attachment(db, work, id, &row["sha256"]).await?;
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
        if row.get("source_capture_id").is_some() {
            check_source_ref(manifest, row)?;
        } else {
            owned |= refs(db, work, std::slice::from_ref(row)).await?;
        }
    }
    Ok(owned)
}

pub(super) fn check_source_ref(manifest: &targets::Manifest, row: &Value) -> Result<()> {
    let id = text(row, "source_capture_id", 512)?;
    let hash = input(exact_sha(&row["sha256"]))?;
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
    let mut evidence = args["evidence_manifest"]
        .as_object()
        .cloned()
        .map(Value::Object)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    evidence
        .as_object_mut()
        .ok_or(Error::Conflict)?
        .remove("acceptance_evidence");
    let checks = input(array(&evidence, "checks", 100))?;
    let items = input(array(&work.ticket, "acceptance", 1_000))?;
    let map = input(array(args, "acceptance_evidence", 1_000))?;
    if work.actor.proof.is_none() || args.get("acceptance_evidence").is_some() {
        let (normalized, uncovered) = input(coverage(items, map, checks))?;
        if !uncovered.is_empty() {
            return Err(Fault::Rule(
                "ACCEPTANCE_EVIDENCE_MISSING",
                json!({"uncovered_items":uncovered}),
            ));
        }
        verify_coverage(db, work, &evidence, &normalized, contributors).await?;
        evidence["acceptance_evidence"] = json!(normalized);
    }
    normalize_measures(&mut evidence)?;
    let kind = evidence["kind"]
        .as_str()
        .unwrap_or(if evidence.get("source_capture").is_some() {
            "source"
        } else {
            "artifact"
        })
        .to_owned();
    match kind.as_str() {
        "decision" => {
            let assigned_owner: bool = sqlx::query_scalar(
                "SELECT assigned_owner FROM checklist.tickets WHERE project_id=$1 AND id=$2",
            )
            .bind(work.project)
            .bind(work.task)
            .fetch_one(&mut *db)
            .await?;
            if !(work.ticket["kind"] == "question"
                || (assigned_owner && policy["allow_human_decision_evidence"] == true))
                || !input(array(&evidence, "artifact_refs", 1_000))?.is_empty()
                || evidence.get("source_capture").is_some()
            {
                return Err(Fault::code("INVALID_INPUT"));
            }
            let decision = text(&evidence["decision"], "text", 64_000)?;
            evidence["decision"] = json!({"text":decision,"sha256":Digest::hash(decision.as_bytes()),
                "origin":work.actor.origin(),"actor":work.actor.principal});
        }
        "artifact"
            if evidence.get("source_capture").is_none() && evidence.get("decision").is_none() => {}
        "source" if evidence.get("decision").is_none() => {
            let capture = text(&evidence["source_capture"], "capture_id", 512)?;
            let record = capture_record(db, work, &attempt.id, capture).await?;
            if record["format"] == crate::source_capture::FORMAT {
                crate::source_capture::validate_submission(&evidence["source_capture"], &record)
                    .map_err(source_capture_fault)?;
            }
            evidence["source_capture"] = record;
        }
        _ => return Err(Fault::code("INVALID_INPUT")),
    }
    evidence["kind"] = json!(kind);
    if evidence.get("playtest_bundle").is_some() {
        normalize_playtest(db, work, &mut evidence).await?;
    }
    let artifacts = input(array(&evidence, "artifact_refs", 1_000))?;
    if evidence["kind"] == "artifact" && artifacts.is_empty() {
        return Err(Fault::code("EVIDENCE_STALE"));
    }
    if evidence["kind"] == "decision" && !artifacts.is_empty() {
        return Err(Fault::code("INVALID_INPUT"));
    }
    refs(db, work, artifacts).await?;
    if evidence.to_string().len() > 180_000 {
        return Err(Fault::code("INVALID_INPUT"));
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
            if !matches!(
                reference["kind"].as_str(),
                Some("attachment" | "check_runner_report")
            ) {
                continue;
            }
            let id = text(reference, "attachment_id", 512)?;
            let entry = attachment(db, work, id, &reference["sha256"]).await?;
            if reference["kind"] == "check_runner_report" {
                let build = text(evidence, "installed_build_id", 512)?;
                let Some(session) = entry.details["author_session_id"].as_str() else {
                    return Err(Fault::code("EVIDENCE_STALE"));
                };
                let Some(binding) = attempts::binding(db, work.project, session).await? else {
                    return Err(Fault::code("EVIDENCE_STALE"));
                };
                if reference["build_id"] != build
                    || entry.details["author"] != binding.principal
                    || !entry.details["description"]
                        .as_str()
                        .is_some_and(|d| d.contains(build))
                    || contributors.iter().any(|c| {
                        c["session_id"] == session
                            || c["principal"] == binding.principal
                            || c["installation"] == binding.installation
                    })
                {
                    return Err(Fault::code("EVIDENCE_STALE"));
                }
            }
        }
    }
    Ok(())
}

fn normalize_measures(evidence: &mut Value) -> Result<()> {
    let rows = input(array(evidence, "measures", 100))?;
    input(super::validation::distinct(rows, "name"))?;
    for row in rows {
        for (key, limit) in [("name", 200), ("unit", 80)] {
            if text(row, key, limit)?.contains(['\n', '\r']) {
                return Err(Fault::code("INVALID_INPUT"));
            }
        }
        for key in ["limit", "before", "after"] {
            let value = &row[key];
            if value.as_f64().is_none_or(|v| !v.is_finite())
                || value.as_u64().is_some_and(|v| v > 9_007_199_254_740_992)
                || value.as_i64().is_some_and(|v| v < -9_007_199_254_740_992)
            {
                return Err(Fault::code("INVALID_INPUT"));
            }
        }
    }
    Ok(())
}

async fn normalize_playtest(
    db: &mut PgConnection,
    work: &Review<'_>,
    evidence: &mut Value,
) -> Result<()> {
    if work.ticket["kind"] != "playtest" {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let bundle = &evidence["playtest_bundle"];
    if bundle.get("id").is_some() {
        return Err(Fault::code("INVALID_INPUT"));
    }
    for key in ["build_id", "version", "platform"] {
        text(&bundle["build"], key, 512)?;
    }
    text(bundle, "scenario", 16_000)?;
    let states = input(array(bundle, "state_files", 100))?;
    let screenshots = input(array(bundle, "screenshots", 100))?;
    let files: Vec<Value> = [bundle["build"].clone(), bundle["log"].clone()]
        .into_iter()
        .chain(states.iter().chain(screenshots).cloned())
        .collect();
    if states.is_empty() || screenshots.is_empty() || files.len() > 100 {
        return Err(Fault::code("INVALID_INPUT"));
    }
    input(super::validation::distinct(&files, "artifact_id"))?;
    let mut artifact_refs = input(array(evidence, "artifact_refs", 1_000))?.to_vec();
    for file in &files {
        if !artifact_refs
            .iter()
            .any(|prior| prior["artifact_id"] == file["artifact_id"])
        {
            artifact_refs.push(json!({"artifact_id":file["artifact_id"],"sha256":file["sha256"]}));
        }
    }
    refs(db, work, &files).await?;
    let prior: Vec<Value> = sqlx::query_scalar(
        "SELECT details->'evidence'->'playtest_bundle' FROM checklist.manifests
         WHERE project_id=$1 AND task_id=$2 AND details->'evidence' ? 'playtest_bundle'",
    )
    .bind(work.project)
    .bind(work.task)
    .fetch_all(db)
    .await?;
    for old in prior {
        if old["build"]["sha256"] != bundle["build"]["sha256"] {
            let reused = old["state_files"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(old["screenshots"].as_array().into_iter().flatten())
                .chain(std::iter::once(&old["log"]))
                .any(|r| {
                    files
                        .iter()
                        .skip(1)
                        .any(|new| new["artifact_id"] == r["artifact_id"])
                });
            if reused {
                return Err(Fault::code("EVIDENCE_STALE"));
            }
        }
    }
    let digest = Digest::canonical(bundle).map_err(|_| Fault::code("INVALID_INPUT"))?;
    evidence["playtest_bundle"]["id"] = new_id().into();
    evidence["playtest_bundle"]["digest"] = json!(digest);
    evidence["playtest_bundle"]["bundle_version"] = 1.into();
    evidence["artifact_refs"] = json!(artifact_refs);
    Ok(())
}

async fn capture_record(
    db: &mut PgConnection,
    work: &Review<'_>,
    attempt: &str,
    capture: &str,
) -> Result<Value> {
    let record = crate::source_capture::load_record(
        db, work.project, work.task, attempt, capture, &work.archives, work.write,
    ).await.map_err(source_capture_fault)?;
    exact_sha(&record["sha256"]).map_err(|_| Fault::code("EVIDENCE_STALE"))?;
    Ok(record)
}
fn source_capture_fault(error: crate::projects::ReadError) -> Fault {
    match error {
        crate::projects::ReadError::Rule(code, details) => Fault::Rule(code, details),
        crate::projects::ReadError::Auth(error) => Fault::from(Error::from(error)),
    }
}

pub(super) async fn check_target(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
) -> Result<()> {
    let evidence = &manifest.details["evidence"];
    if manifest.digest
        != Digest::canonical(evidence)
            .map_err(|_| Error::InvalidInput)?
            .as_bytes()
    {
        return Err(Fault::code("EVIDENCE_STALE"));
    }
    let artifacts = input(array(evidence, "artifact_refs", 1_000))?;
    match evidence["kind"].as_str() {
        Some("decision") if artifacts.is_empty() => {
            let text = text(&evidence["decision"], "text", 64_000)?;
            if evidence["decision"]["sha256"] != json!(Digest::hash(text.as_bytes())) {
                return Err(Fault::code("EVIDENCE_STALE"));
            }
        }
        Some("source") => {
            let capture = text(&evidence["source_capture"], "capture_id", 512)?;
            let attempt = manifest
                .attempt
                .as_deref()
                .ok_or_else(|| Fault::code("EVIDENCE_STALE"))?;
            if capture_record(db, work, attempt, capture).await? != evidence["source_capture"] {
                return Err(Fault::code("EVIDENCE_STALE"));
            }
        }
        Some("artifact") if !artifacts.is_empty() => (),
        _ => return Err(Fault::code("EVIDENCE_STALE")),
    }
    refs(db, work, artifacts).await?;
    let map = input(array(evidence, "acceptance_evidence", 1_000))?;
    let mut verified = BTreeSet::new();
    for row in map {
        for entry in input(array(row, "evidence_refs", 100))? {
            if matches!(
                entry["kind"].as_str(),
                Some("attachment" | "check_runner_report")
            ) {
                let id = text(entry, "attachment_id", 512)?;
                if verified.insert((id, input(exact_sha(&entry["sha256"]))?)) {
                    attachment(db, work, id, &entry["sha256"]).await?;
                }
            }
        }
    }
    Ok(())
}

/// Validated report bytes for the 4A preparation phase. Only the object store
/// receives these bytes; PostgreSQL records its finalized object and digest.
pub struct Report<'a> {
    pub title: &'a str,
    pub bytes: &'a [u8],
    pub digest: Digest,
}

pub fn report_input(args: &Value) -> std::result::Result<Report<'_>, crate::projects::ReadError> {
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
      .fetch_optional(&mut *db).await?.ok_or_else(|| Fault::code("EVIDENCE_STALE"))?;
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
