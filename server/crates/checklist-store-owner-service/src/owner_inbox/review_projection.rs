//! Owner review context and review preparation projections.

use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use checklist_store_review_mutations::review::{
    Archives, DirectionProof, owner_context_with_archives, owner_direction_cursor,
    prepare_review_reply,
};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Select the canonical review context shape after owner project admission.
pub struct OwnerReviewRead<'a> {
    pub project: &'a str,
    pub request: &'a str,
    pub principal: &'a str,
    pub args: &'a Value,
    pub method: &'static str,
    pub archives: &'a Archives,
}

pub async fn review_projection(
    proof: &DirectionProof<'_>,
    db: &mut PgConnection,
    read: OwnerReviewRead<'_>,
) -> Result<Value, ReadError> {
    if read.method == "review_context"
        && read.args.as_object().is_some_and(|args| {
            args.keys()
                .all(|key| matches!(key.as_str(), "review_request_id" | "project_id"))
        })
    {
        return review_context(proof, db, read.project, read.request, read.principal).await;
    }
    let mut result = owner_context_with_archives(
        db,
        read.project,
        read.request,
        read.args,
        read.principal,
        read.archives,
    )
    .await?;
    if read.method == "review_prepare" {
        return prepare_review_reply(result, read.args);
    }
    let task = result["task"]["id"].as_str().ok_or(Error::Conflict)?;
    result["direction_cursor"] =
        json!(owner_direction_cursor(proof, db, read.project, task, read.principal).await?);
    Ok(result)
}

async fn review_context(
    proof: &DirectionProof<'_>,
    db: &mut PgConnection,
    project: &str,
    review: &str,
    principal: &str,
) -> Result<Value, ReadError> {
    let mut projection = checklist_store_owner::request_detail::review_target(db, project, review)
        .await?
        .ok_or(Error::NotFound)?;
    let task = projection["task"]["id"].as_str().ok_or(Error::Conflict)?;
    let manifest = projection["target_manifest"]["id"]
        .as_str()
        .ok_or(Error::Conflict)?;
    let previous =
        checklist_store_owner::retained_inspection::prior_review(db, project, task, manifest)
            .await?;
    projection["direction_cursor"] =
        json!(owner_direction_cursor(proof, db, project, task, principal).await?);
    projection["previous_inspection_targets"] = json!(previous);
    Ok(projection)
}
