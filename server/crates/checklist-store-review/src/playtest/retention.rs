use super::{AttachmentScope, attachment};
use crate::helpers::text_field as text;
use checklist_domain::review::Verdict;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub async fn retain(
    db: &mut PgConnection,
    scope: AttachmentScope<'_>,
    bundle: &Value,
    args: &Value,
    details: &Value,
    verdict: Verdict,
) -> Result<Option<Vec<Value>>, Fault> {
    match args.get("retain_cited_files").map(Value::as_bool) {
        None | Some(Some(false)) => return Ok(None),
        Some(Some(true))
            if bundle.is_object() && matches!(verdict, Verdict::Pass | Verdict::Reject) => {}
        _ => {
            return Err(Fault::Rule(
                "INVALID_INPUT",
                json!({
                    "field":"retain_cited_files","expected":"boolean, true only for an assessed Playtest pass or reject"
                }),
            ));
        }
    }
    let cited = cited_artifacts(details);
    let files = crate::manifest::bundle_files(bundle)
        .map_err(|error| Fault::Rule("INVALID_INPUT", error.details()))?;
    let mut retained = Vec::new();
    for file in files {
        let id = text(&file, "artifact_id", 512)?;
        if !cited.contains(id) {
            continue;
        }
        attachment(db, scope, id, &file["sha256"]).await?;
        sqlx::query(
            "UPDATE checklist.attachments SET keep_original=true,revision=revision+1
             WHERE project_id=$1 AND task_id=$2 AND id=$3 AND NOT keep_original",
        )
        .bind(scope.project)
        .bind(scope.task)
        .bind(id)
        .execute(&mut *db)
        .await?;
        retained.push(json!({"artifact_id":id,"sha256":file["sha256"]}));
    }
    Ok(Some(retained))
}

fn cited_artifacts(details: &Value) -> BTreeSet<&str> {
    let assessment = &details["review_assessment"];
    let rows = [
        "acceptance",
        "project_requirements",
        "additional_requirements",
    ]
    .into_iter()
    .flat_map(|section| assessment[section].as_array().into_iter().flatten());
    std::iter::once(assessment)
        .chain(rows)
        .chain(details["checks"].as_array().into_iter().flatten())
        .flat_map(|row| row["evidence_refs"].as_array().into_iter().flatten())
        .filter_map(|reference| reference["artifact_id"].as_str())
        .collect()
}
