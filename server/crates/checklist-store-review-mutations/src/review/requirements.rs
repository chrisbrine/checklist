//! Review requirements are resolved from current policy at claim. Manifest
//! gate policy and an active review's applied requirements are separate.

use super::{Result, Review, actor, attempts, input, validation};
use checklist_domain::identity::Digest;
use checklist_store_authority::Subject;
use checklist_store_core::Error;
use checklist_store_projects::{Fault, ReadError};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

const CLASSES: [&str; 4] = ["reviewer_report", "source_capture", "image", "text_record"];

fn resolve(work: &Review<'_>) -> Result<Value> {
    let kind = work.ticket["kind"].as_str().unwrap_or("work");
    let policy = &work.settings["policy"];
    let config = &policy["review_requirements"];
    let default = json!({
        "checks":[{"id":"acceptance","text":"Assess every applicable acceptance and project requirement on the exact target."}],
        "reject_bar":"Reject a supported unmet requirement or actionable defect. Report blocked when necessary evidence or access is unavailable.",
        "required_evidence_types":[]
    });
    let overrides = input(validation::array(config, "kind_overrides", 5))?;
    input(validation::distinct(overrides, "kind"))?;
    let selected = overrides
        .iter()
        .find(|row| row["kind"] == kind)
        .and_then(|rule| rule.get("requirement"))
        .or_else(|| config.get("default"))
        .unwrap_or(&default);
    let rule = normalize(selected)?;
    let revision = work.settings["policy_revision"].as_i64().unwrap_or(1);
    let policy_digest = Digest::canonical(policy).map_err(|_| Error::InvalidInput)?;
    let digest = requirement_digest(
        work.project,
        kind,
        revision,
        &policy_digest.to_string(),
        &rule,
    )?;
    Ok(
        json!({"version":1,"project_id":work.project,"task_kind":kind,"policy_revision":revision,
        "policy_sha256":policy_digest,"requirement":rule,"sha256":digest}),
    )
}

fn normalize(rule: &Value) -> Result<Value> {
    if rule.as_object().is_none_or(|object| object.len() != 3)
        || !["checks", "reject_bar", "required_evidence_types"]
            .iter()
            .all(|key| rule.get(*key).is_some())
    {
        return Err(Fault::code("REVIEW_REQUIREMENT_STALE"));
    }
    let checks = input(validation::array(rule, "checks", 20))?;
    let mut ids = BTreeSet::new();
    for check in checks {
        let id = check["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or_else(|| Fault::code("REVIEW_REQUIREMENT_STALE"))?;
        if !ids.insert(id) || check.as_object().is_none_or(|object| object.len() != 2) {
            return Err(Fault::code("REVIEW_REQUIREMENT_STALE"));
        }
        exact_text(&check["text"], 2_000)?;
    }
    let reject_bar = exact_text(&rule["reject_bar"], 4_000)?;
    let requested = input(validation::array(rule, "required_evidence_types", 4))?;
    let classes: Vec<_> = CLASSES
        .into_iter()
        .filter(|class| requested.iter().any(|val| val == class))
        .collect();
    if requested.len() != classes.len() {
        return Err(Fault::code("REVIEW_REQUIREMENT_STALE"));
    }
    Ok(json!({"checks":checks,"reject_bar":reject_bar,"required_evidence_types":classes}))
}

pub(super) fn exact_text(value: &Value, limit: usize) -> Result<&str> {
    value
        .as_str()
        .filter(|text| !text.trim().is_empty() && text.len() <= limit)
        .ok_or_else(|| Fault::code("REVIEW_REQUIREMENT_STALE"))
}

fn requirement_digest(
    project: &str,
    kind: &str,
    revision: i64,
    policy_digest: &str,
    rule: &Value,
) -> Result<Digest> {
    let mut bytes = Vec::new();
    let mut push = |field: &str| {
        bytes.extend_from_slice(field.len().to_string().as_bytes());
        bytes.push(b':');
        bytes.extend_from_slice(field.as_bytes());
    };
    let checks = input(validation::array(rule, "checks", 20))?;
    let classes = input(validation::array(rule, "required_evidence_types", 4))?;
    for field in [
        "checklist-review-requirement-v1",
        project,
        &revision.to_string(),
        policy_digest,
        kind,
        &checks.len().to_string(),
    ] {
        push(field);
    }
    for check in checks {
        push(check["id"].as_str().ok_or(Error::Conflict)?);
        push(check["text"].as_str().ok_or(Error::Conflict)?);
    }
    push(rule["reject_bar"].as_str().ok_or(Error::Conflict)?);
    push(&classes.len().to_string());
    for class in classes {
        push(class.as_str().ok_or(Error::Conflict)?);
    }
    Ok(Digest::hash(&bytes))
}

pub(super) fn applied(
    work: &Review<'_>,
    attempt: Option<&attempts::Attempt>,
) -> Result<(Value, &'static str)> {
    let Some(attempt) = attempt else {
        return Ok((resolve(work)?, "preview"));
    };
    let snapshot = &attempt.details["review_requirement_snapshot"];
    if !snapshot.is_object() {
        return Err(Fault::code("REVIEW_REQUIREMENT_RECLAIM_REQUIRED"));
    }
    let hash = input(validation::exact_sha(&snapshot["policy_sha256"]))?;
    let revision = snapshot["policy_revision"]
        .as_i64()
        .filter(|revision| *revision > 0)
        .ok_or_else(|| Fault::code("REVIEW_REQUIREMENT_STALE"))?;
    let kind = work.ticket["kind"].as_str().unwrap_or("work");
    let rule = normalize(&snapshot["requirement"])?;
    if snapshot["version"] != 1
        || snapshot["project_id"] != work.project
        || snapshot["task_kind"] != kind
        || snapshot["sha256"]
            != json!(requirement_digest(
                work.project,
                kind,
                revision,
                hash,
                &rule
            )?)
    {
        return Err(Fault::code("REVIEW_REQUIREMENT_STALE"));
    }
    Ok((snapshot.clone(), "applied"))
}

/// Call within the authority claim transaction after the new active review
/// exists, before events/receipt commit. Existing applied claims are read back.
pub async fn pin_review_requirements(
    db: &mut PgConnection,
    p: &str,
    attempt: &str,
    subject: &Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    let a = attempts::load(db, p, attempt).await?;
    let work = Review::load(db, p, &a.task, actor(subject)).await?;
    a.live_top(&work.claim(), "review")?;
    if a.session.as_deref() != Some(&work.actor.issuer)
        || a.generation != Some(work.actor.generation)
        || a.principal.as_deref() != Some(&work.actor.principal)
        || work.ticket["current_manifest_id"].as_str() != a.manifest.as_deref()
    {
        return Err(Fault::code("STALE_CLAIM").into());
    }
    if !a.details["review_requirement_snapshot"].is_null() {
        return Ok(applied(&work, Some(&a))?.0);
    }
    if a.revision != 1 {
        return Err(Fault::code("REVIEW_REQUIREMENT_RECLAIM_REQUIRED").into());
    }
    let snapshot = resolve(&work)?;
    sqlx::query(
        "UPDATE checklist.attempts SET details=details || jsonb_build_object('review_requirement_snapshot',$3::jsonb)
          WHERE project_id=$1 AND id=$2 AND state='active' AND phase='review'
            AND NOT (details ? 'review_requirement_snapshot')",
    ).bind(p).bind(attempt).bind(&snapshot).execute(db).await?;
    Ok(snapshot)
}
