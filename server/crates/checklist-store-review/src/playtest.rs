//! Immutable playtest bundle normalization and retention.
mod retention;
pub use retention::retain;

use crate::evidence_attachment::{AttachmentScope, attachment};
use crate::manifest;
use crate::validation::{Invalid, array_at, text_at};
use checklist_domain::{identity::Digest, review::Verdict};
use checklist_store_projects::{Fault, new_id};
use serde_json::{Value, json};
use sqlx::PgConnection;

fn invalid(error: Invalid) -> Fault {
    Fault::Rule("INVALID_INPUT", error.details())
}

fn bad(field: &str, expected: &str) -> Fault {
    invalid(Invalid::new(field, expected))
}

pub async fn normalize(
    db: &mut PgConnection,
    scope: AttachmentScope<'_>,
    kind: &Value,
    evidence: &mut Value,
) -> Result<(), Fault> {
    if *kind != "playtest" {
        return Err(bad(
            "evidence_manifest.playtest_bundle",
            "absent unless the ticket kind is playtest",
        ));
    }
    let bundle = &evidence["playtest_bundle"];
    let files = manifest::playtest_files(bundle).map_err(invalid)?;
    let field = "evidence_manifest.artifact_refs";
    let mut artifact_refs = array_at(evidence, "artifact_refs", field, 1_000)
        .map_err(invalid)?
        .to_vec();
    for file in &files {
        merge_artifact(&mut artifact_refs, file);
    }
    for file in &files {
        let id = text_at(
            &file["artifact_id"],
            "evidence_manifest.playtest_bundle.artifact_id",
            512,
        )
        .map_err(invalid)?;
        attachment(db, scope, id, &file["sha256"]).await?;
    }
    let prior: Vec<Value> = sqlx::query_scalar(
        "SELECT details->'evidence'->'playtest_bundle' FROM checklist.manifests
         WHERE project_id=$1 AND task_id=$2 AND details->'evidence' ? 'playtest_bundle'",
    )
    .bind(scope.project)
    .bind(scope.task)
    .fetch_all(db)
    .await?;
    verify_playtest_reuse(bundle, &files, prior)?;
    let digest = Digest::canonical(bundle)
        .map_err(|_| bad("evidence_manifest.playtest_bundle", "canonical JSON"))?;
    evidence["playtest_bundle"]["id"] = new_id().into();
    evidence["playtest_bundle"]["digest"] = json!(digest);
    evidence["playtest_bundle"]["bundle_version"] = 1.into();
    evidence["artifact_refs"] = json!(artifact_refs);
    Ok(())
}

fn merge_artifact(refs: &mut Vec<Value>, file: &Value) {
    if refs
        .iter()
        .all(|prior| prior["artifact_id"] != file["artifact_id"])
    {
        refs.push(json!({"artifact_id":file["artifact_id"],"sha256":file["sha256"]}));
    }
}

fn verify_playtest_reuse(bundle: &Value, files: &[Value], prior: Vec<Value>) -> Result<(), Fault> {
    let build = &bundle["build"]["sha256"];
    if let Some(old) = prior
        .iter()
        .find(|old| old["build"]["sha256"] != *build && reuses_run_files(old, files))
    {
        return Err(Fault::stale_evidence(
            "playtest_build_changed",
            json!({"build_sha256":build}),
            json!({"reused_evidence_build_sha256":old["build"]["sha256"]}),
            "Attach fresh run evidence for the submitted build.",
        ));
    }
    Ok(())
}

fn reuses_run_files(prior: &Value, files: &[Value]) -> bool {
    let mut run_files = prior["state_files"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(prior["screenshots"].as_array().into_iter().flatten())
        .chain(std::iter::once(&prior["log"]));
    run_files.any(|old| {
        files
            .iter()
            .skip(2)
            .any(|new| new["artifact_id"] == old["artifact_id"])
    })
}

pub fn requires_judgments(evidence: &Value, verdict: Verdict) -> bool {
    matches!(verdict, Verdict::Pass | Verdict::Reject)
        && evidence["playtest_bundle"].is_object()
}

pub fn validate_judgments(
    playtest: bool,
    assessment: &Value,
    publishing_saved_draft: bool,
) -> Result<(), Fault> {
    // Saved drafts already passed rehearsal under the input rules at the time.
    if playtest && !publishing_saved_draft
        && crate::validation::array(assessment, "acceptance", 1_000).map_err(Fault::code)?
        .iter()
        .any(|row| !matches!(row["result"].as_str(), Some("pass" | "fail")))
    {
        return Err(Fault::Rule("REVIEW_ASSESSMENT_INCOMPLETE", json!({
            "field":"review_assessment.acceptance","expected":"pass or fail for each Playtest acceptance item"
        })));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
