//! Immutable evidence normalization and scoped managed-original checks.
mod kind;
mod runner;
mod target;

pub(super) use target::check_target;

use super::validation::{Invalid, array, array_at, coverage, exact_sha, text_at};
use super::{Result, Review, attempts, input, targets, text};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use checklist_store_review::evidence_attachment::{self, Attachment, AttachmentScope};
use checklist_store_review::evidence_attachment_batch::PrefetchedAttachments;
use checklist_store_review::report_body::{Report, parse_report};
use checklist_store_review::{council, manifest};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

pub(super) fn attachment_scope<'a>(work: &Review<'a>) -> AttachmentScope<'a> {
    AttachmentScope {
        project: work.project,
        task: work.task,
        write: work.write,
    }
}

fn invalid(e: Invalid) -> Fault {
    Fault::Rule("INVALID_INPUT", e.details())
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
    evidence_attachment::attachment(db, attachment_scope(work), id, sha).await
}

pub(super) async fn refs(db: &mut PgConnection, work: &Review<'_>, rows: &[Value]) -> Result<bool> {
    let ids: Vec<&str> = rows
        .iter()
        .filter_map(|r| r["artifact_id"].as_str())
        .collect();
    let loaded = PrefetchedAttachments::load(db, attachment_scope(work), &ids).await?;
    loaded.check_refs(rows, &work.actor.principal, &work.actor.issuer)
}

pub(super) fn selected_refs_loaded(
    work: &Review<'_>,
    manifest: &targets::Manifest,
    rows: &[Value],
    loaded: &PrefetchedAttachments,
) -> Result<bool> {
    let owner = (work.actor.principal.as_str(), work.actor.issuer.as_str());
    loaded.selected_refs(&manifest.id, &manifest.details["evidence"], rows, owner)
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
        let (norm, uncovered) = coverage(items, map, checks).map_err(invalid)?;
        if !uncovered.is_empty() {
            return Err(Fault::Rule(
                "ACCEPTANCE_EVIDENCE_MISSING",
                json!({"uncovered_items": uncovered}),
            ));
        }
        verify_coverage(db, work, &evidence, &norm, contributors).await?;
        evidence["acceptance_evidence"] = json!(norm);
    }
    manifest::measures(&evidence, "evidence_manifest.measures").map_err(invalid)?;
    kind::normalize(db, work, &mut evidence, attempt, policy).await?;
    if evidence.get("playtest_bundle").is_some() {
        checklist_store_review::playtest::normalize(
            db,
            attachment_scope(work),
            &work.ticket["kind"],
            &mut evidence,
        )
        .await?;
    }
    verify_artifacts(db, work, &evidence).await?;
    let check = council::Submission {
        scope: attachment_scope(work),
        ticket: &work.ticket,
        attempt: &attempt.details,
        policy,
        contributors,
    };
    council::verify(db, check, &mut evidence).await?;
    if evidence.to_string().len() > 180_000 {
        return Err(bad("evidence_manifest", "at most 180000 bytes as JSON"));
    }
    Ok(evidence)
}

async fn verify_artifacts(
    db: &mut PgConnection,
    work: &Review<'_>,
    evidence: &Value,
) -> Result<()> {
    let field = "evidence_manifest.artifact_refs";
    let arts = array_at(evidence, "artifact_refs", field, 1_000).map_err(invalid)?;
    if evidence["kind"] == "artifact" && arts.is_empty() {
        return Err(Fault::stale_evidence(
            "artifact_refs_missing",
            json!({"minimum_artifact_refs":1}),
            json!({"artifact_refs":0}),
            "Attach an artifact and include its ID and digest.",
        ));
    }
    if evidence["kind"] == "decision" && !arts.is_empty() {
        return Err(bad(field, "empty array for kind decision"));
    }
    manifest::artifact_refs(field, arts).map_err(invalid)?;
    refs(db, work, arts).await.map(|_| ())
}

async fn verify_coverage(
    db: &mut PgConnection,
    work: &Review<'_>,
    evidence: &Value,
    map: &[Value],
    contributors: &[Value],
) -> Result<()> {
    let ids = coverage_attachment_ids(map);
    let loaded = PrefetchedAttachments::load(db, attachment_scope(work), &ids).await?;
    for row in map {
        let idx = usize::try_from(row["item"].as_u64().unwrap_or(0)).unwrap_or(0);
        for r in input(array(row, "evidence_refs", 100))? {
            verify_reference(db, work, evidence, r, contributors, &loaded)
                .await
                .map_err(|e| checklist_store_review::rubric::annotate_item_fault(e, idx))?;
        }
    }
    let proof = work.actor.proof.is_some();
    checklist_store_review::rubric::verify_owner_proofs(db, work.project, work.task, proof, map)
        .await
}

fn coverage_attachment_ids(map: &[Value]) -> Vec<&str> {
    map.iter()
        .flat_map(|row| row["evidence_refs"].as_array().into_iter().flatten())
        .filter(|r| {
            matches!(
                r["kind"].as_str(),
                Some("attachment" | "check_runner_report")
            )
        })
        .filter_map(|r| r["attachment_id"].as_str())
        .collect()
}

async fn capture_record(
    db: &mut PgConnection,
    work: &Review<'_>,
    attempt: &str,
    capture: &str,
) -> Result<Value> {
    let target = checklist_store_native::source_capture::CaptureTarget {
        project: work.project,
        task: work.task,
        attempt,
        capture,
    };
    checklist_store_native::source_capture::load_record(db, target, &work.archives, work.write)
        .await
        .map_err(source_capture_fault)
}

fn source_capture_fault(error: checklist_store_projects::ReadError) -> Fault {
    match error {
        checklist_store_projects::ReadError::Rule(c, d) => Fault::Rule(c, d),
        checklist_store_projects::ReadError::Auth(a) => Fault::from(Error::from(a)),
    }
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
        measures,
    } = parse_report(args)?;
    let binding = attempts::authorized(db, work.project, &work.actor)
        .await?
        .ok_or_else(|| Fault::code("HUMAN_CHANNEL_REQUIRED"))?;
    let scope = AttachmentScope {
        project: work.project,
        task: work.task,
        write: true,
    };
    let (att, obj, before) =
        evidence_attachment::published_upload(db, scope, &work.actor, upload, hash, bytes.len())
            .await?;
    evidence_attachment::ensure_report_binding(
        &before,
        &attempt.id,
        &manifest.id,
        obj,
        title,
        measures,
    )?;
    let mut output = json!({"id":att,"artifact_id":att,"sha256":hash,"title":title,"mode":"managed","availability":"available","target_manifest_id":manifest.id});
    if let Some(m) = measures {
        output["measures"] = m.clone();
    }
    if before["review_attempt_id"].is_null() {
        let mut details = json!({"author_session_id":work.actor.issuer,"author_installation":binding.installation,
            "review_attempt_id":attempt.id,"review_request_id":request.id,"target_manifest_id":manifest.id,
            "evidence_class":"reviewer_report","review_object_id":obj,"review_report_title":title,"description":title});
        if let Some(m) = measures {
            details["measures"] = m.clone();
        }
        sqlx::query("UPDATE checklist.attachments SET revision=revision+1,details=details || $4::jsonb WHERE project_id=$1 AND task_id=$2 AND id=$3")
            .bind(work.project).bind(work.task).bind(&att).bind(details).execute(db).await?;
        work.event("review_evidence_added", output.clone())?;
    }
    Ok(output)
}

async fn verify_reference(
    db: &mut PgConnection,
    work: &Review<'_>,
    evidence: &Value,
    r: &Value,
    contributors: &[Value],
    loaded: &PrefetchedAttachments,
) -> Result<()> {
    if !matches!(
        r["kind"].as_str(),
        Some("attachment" | "check_runner_report")
    ) {
        return Ok(());
    }
    let id = text(r, "attachment_id", 512)?;
    loaded.resolve(id, &r["sha256"])?;
    if r["kind"] == "check_runner_report" {
        runner::verify(db, work, evidence, id, r, contributors).await?;
    }
    Ok(())
}

async fn acceptance_attachments(
    db: &mut PgConnection,
    work: &Review<'_>,
    map: &[Value],
) -> Result<()> {
    let (mut pairs, mut seen) = (Vec::new(), BTreeSet::new());
    for row in map {
        collect_row_attachments(row, &mut seen, &mut pairs)?;
    }
    let ids: Vec<&str> = pairs.iter().map(|(id, _)| *id).collect();
    let loaded = PrefetchedAttachments::load(db, attachment_scope(work), &ids).await?;
    for (id, sha) in pairs {
        loaded.resolve(id, sha)?;
    }
    Ok(())
}

fn collect_row_attachments<'a>(
    row: &'a Value,
    seen: &mut BTreeSet<(&'a str, &'a str)>,
    pairs: &mut Vec<(&'a str, &'a Value)>,
) -> Result<()> {
    for e in input(array(row, "evidence_refs", 100))? {
        if !matches!(
            e["kind"].as_str(),
            Some("attachment" | "check_runner_report")
        ) {
            continue;
        }
        let id = text(e, "attachment_id", 512)?;
        if seen.insert((id, input(exact_sha(&e["sha256"]))?)) {
            pairs.push((id, &e["sha256"]));
        }
    }
    Ok(())
}
