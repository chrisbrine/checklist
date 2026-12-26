use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_projects::{Fault, ReadError};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Extend the existing authorized owner request within its read snapshot.
pub async fn request_detail(db: &mut PgConnection, request: Value) -> Result<Value, ReadError> {
    let project = request["project_id"].as_str().ok_or(Error::Conflict)?;
    let id = request["id"].as_str().ok_or(Error::Conflict)?;
    let fields = form_fields(db, project, id).await?;
    request_detail_from_row(
        db,
        request,
        &fields["form"],
        fields["target_attachment_id"].as_str(),
        fields["target_manifest_id"].as_str(),
    )
    .await
}

/// Project from the same row that supplied the authorized request detail.
pub async fn request_detail_from_row(
    db: &mut PgConnection,
    mut request: Value,
    form: &Value,
    target_attachment_id: Option<&str>,
    target_manifest_id: Option<&str>,
) -> Result<Value, ReadError> {
    let target: Option<Value> = match (
        request["task_id"].as_str(),
        target_attachment_id,
        request["target_sha256"].as_str(),
    ) {
        (Some(task), Some(attachment), Some(sha256)) => {
            let project = request["project_id"].as_str().ok_or(Error::Conflict)?;
            sqlx::query_scalar(concat!(
                "WITH target AS (SELECT $1::text AS project_id,$2::text AS task_id,
                    $3::text AS target_attachment_id,decode($4::text,'hex') AS target_digest) ",
                include_str!("attachment.sql"),
            ))
            .bind(project)
            .bind(task)
            .bind(attachment)
            .bind(sha256)
            .fetch_optional(&mut *db)
            .await
            .map_err(Error::from)?
        }
        _ => None,
    };
    request["form_identity"] = json!(form_identity(form)?);
    request["target_attachment_id"] = json!(target_attachment_id);
    request["target_manifest_id"] = json!(target_manifest_id);
    if request.get("questions").is_none() {
        request["questions"] = json!([]);
    }
    request["owner_actions"] = actions(request["state"].as_str(), request["task_id"].as_str(), request["owner_snoozed"] == true);
    request["inspection_targets"] = json!(target.into_iter().collect::<Vec<_>>());
    request["previous_inspection_targets"] =
        json!(super::retained_inspection::prior_request(db, &request).await?);
    project_response_continuations(db, &mut request).await?;
    Ok(request)
}

async fn project_response_continuations(
    db: &mut PgConnection,
    request: &mut Value,
) -> Result<(), ReadError> {
    let mut links = std::collections::BTreeMap::new();
    if let Some(task) = request["task_id"].as_str() {
        let pairs: Vec<(String, String)> =
            sqlx::query_as(concat!(include_str!("response_continuations.sql"),
                include_str!("../../checklist-store-core/src/response_proof.sql"),
                " AND m.task_id=$3 GROUP BY a.id HAVING count(*)=1"))
                .bind(request["project_id"].as_str().ok_or(Error::Conflict)?)
                .bind(request["id"].as_str().ok_or(Error::Conflict)?)
                .bind(task)
                .fetch_all(db)
                .await?;
        links.extend(pairs);
    }
    let latest = request["responses"]
        .as_array_mut()
        .and_then(|responses| {
            for response in responses.iter_mut() {
                let linked = response["id"].as_str().and_then(|id| links.get(id));
                response["continuation_message_id"] = json!(linked);
            }
            responses
                .last()
                .map(|response| response["continuation_message_id"].clone())
        })
        .unwrap_or_default();
    if latest != request["continuation_message_id"] {
        request["continuation_deliveries"] = json!([]);
        request["continuation_delivery"] = Value::Null;
    }
    request["continuation_message_id"] = latest;
    Ok(())
}

async fn form_fields(db: &mut PgConnection, project: &str, request: &str) -> Result<Value, Error> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('form',form,'form_revision',form_revision,
                 'target_attachment_id',target_attachment_id,'target_manifest_id',target_manifest_id)
         FROM checklist.human_requests WHERE project_id=$1 AND id=$2",
    ).bind(project).bind(request).fetch_optional(db).await?.ok_or(Error::NotFound)
}

/// Check the form named by the signed client while preserving earlier callers.
pub async fn validate_form(
    db: &mut PgConnection,
    project: &str,
    request: &str,
    args: &Value,
) -> Result<(), ReadError> {
    if args.get("form_revision").is_none() && args.get("form_identity").is_none() {
        return Ok(());
    }
    let observed = form_fields(db, project, request).await?;
    validate_form_from_row(
        &observed["form"],
        observed["form_revision"].as_i64().ok_or(Error::Conflict)?,
        args,
    )
}

/// Validate against the row already locked by the request writer.
pub fn validate_form_from_row(
    form: &Value,
    form_revision: i64,
    args: &Value,
) -> Result<(), ReadError> {
    if args
        .get("form_revision")
        .is_some_and(|value| value.as_i64() != Some(form_revision))
    {
        return Err(ReadError::Rule("REQUEST_CHANGED", json!({})));
    }
    if let Some(identity) = args.get("form_identity")
        && identity != &json!(form_identity(form)?)
    {
        return Err(ReadError::Rule("REQUEST_CHANGED", json!({})));
    }
    Ok(())
}

fn form_identity(form: &Value) -> Result<Digest, Error> {
    Ok(Digest::canonical(form)?)
}

async fn attachment(
    db: &mut PgConnection,
    project: &str,
    request: &str,
) -> Result<Option<Value>, Error> {
    Ok(sqlx::query_scalar(concat!(
        "WITH target AS (SELECT project_id,task_id,target_attachment_id,target_digest
           FROM checklist.human_requests WHERE project_id=$1 AND id=$2) ",
        include_str!("attachment.sql"),
    ))
    .bind(project)
    .bind(request)
    .fetch_optional(db)
    .await?)
}

pub async fn review_target(
    db: &mut PgConnection,
    project: &str,
    review: &str,
) -> Result<Option<Value>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'task',jsonb_build_object('id',t.id,'project_id',t.project_id,'revision',t.revision),
             'review_request',jsonb_build_object('id',r.id,'revision',r.revision,'target_manifest_id',r.manifest_id),
             'target_manifest',jsonb_build_object('id',m.id,'sha256',encode(m.digest,'hex')))
         FROM checklist.review_requests r
         JOIN checklist.tickets t ON (t.project_id,t.id)=(r.project_id,r.task_id)
         JOIN checklist.manifests m ON (m.project_id,m.task_id,m.id)=(r.project_id,r.task_id,r.manifest_id)
         WHERE r.project_id=$1 AND r.id=$2 AND r.gate='human_approval' AND NOT t.purged
           AND EXISTS (SELECT FROM checklist.human_requests h
               WHERE (h.project_id,h.task_id,h.target_manifest_id)=(r.project_id,r.task_id,r.manifest_id)
                 AND h.details->>'review_request_id'=r.id)",
    ).bind(project).bind(review).fetch_optional(db).await?)
}

/// Call under the existing work/ticket write fences before storing a complete
/// answer. The owner signature covers the supplied fields and the request.
pub async fn validate_review_answer(
    db: &mut PgConnection,
    project: &str,
    request: &str,
    args: &Value,
) -> Result<(), ReadError> {
    let fields = [
        "review_request_id",
        "expected_review_request_revision",
        "target_manifest_id",
        "target_manifest_sha256",
        "expected_task_revision",
    ];
    if fields.iter().any(|field| args.get(field).is_some()) {
        let review = args["review_request_id"]
            .as_str()
            .ok_or(Error::InvalidInput)?;
        let exact = review_target(db, project, review)
            .await?
            .ok_or(Error::NotFound)?;
        let bound: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.human_requests
                WHERE project_id=$1 AND id=$2 AND details->>'review_request_id'=$3)",
        )
        .bind(project)
        .bind(request)
        .bind(review)
        .fetch_one(&mut *db)
        .await?;
        if !bound
            || args["expected_review_request_revision"] != exact["review_request"]["revision"]
            || args["target_manifest_id"] != exact["target_manifest"]["id"]
            || args["target_manifest_sha256"] != exact["target_manifest"]["sha256"]
            || args["expected_task_revision"] != exact["task"]["revision"]
        {
            return Err(ReadError::Rule("REVIEW_TARGET_MISMATCH", json!({})));
        }
    }
    if let Some(inspected) = args.get("inspected_evidence") {
        let current = attachment(db, project, request).await?;
        let inspected = inspected.as_array().ok_or(Error::InvalidInput)?;
        let matches = match &current {
            Some(current) if inspected.len() == 1 => {
                inspected[0]["attachment_id"] == current["attachment_id"]
                    && inspected[0]["object_version"] == current["object_version"]
                    && inspected[0]["sha256"] == current["sha256"]
            }
            None => inspected.is_empty(),
            _ => false,
        };
        if !matches {
            let actual = inspected.first();
            return Err(Fault::stale_evidence(
                "inspection_changed",
                json!({"request_id":request,"attachment_id":current.as_ref().and_then(|a| a["attachment_id"].as_str()),
                    "object_version":current.as_ref().and_then(|a| a["object_version"].as_i64())}),
                json!({"attachment_id":actual.and_then(|a| a["attachment_id"].as_str()),
                    "object_version":actual.and_then(|a| a["object_version"].as_i64()),"inspected_count":inspected.len()}),
                "Open the current request and inspect its current attachment.",
            ).into());
        }
    }
    Ok(())
}

pub fn actions(state:Option<&str>, task:Option<&str>, snoozed:bool)->Value {
    let snooze = if snoozed {
        "unsnooze"
    } else {
        "snooze"
    };
    match (state, task) {
        (Some("pending"), Some(_)) => json!([
            "answer",
            "partial",
            "clarification",
            "cannot_do",
            snooze,
            "cancel"
        ]),
        (Some("pending"), None) => json!([snooze, "cancel"]),
        _ => json!([]),
    }
}
