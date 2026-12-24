//! Exact managed and verified external-reference attachment lookups shared by evidence validators.
use crate::validation::exact_sha;
use checklist_domain::identity::Digest;
use checklist_store_core::evidence_mismatch::{
    missing_attachment_details, non_target_attachment_details,
};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

#[derive(Clone, Copy)]
pub struct AttachmentScope<'a> {
    pub project: &'a str,
    pub task: &'a str,
    pub write: bool,
}

#[derive(Clone, Copy)]
pub struct ReviewerReportScope<'a> {
    pub scope: AttachmentScope<'a>,
    pub manifest: &'a str,
    pub principal: &'a str,
    pub session: &'a str,
}

pub async fn reviewer_report_ref(
    db: &mut PgConnection,
    check: ReviewerReportScope<'_>,
    reference: &Value,
) -> Result<(), Fault> {
    let mismatch = |id| Fault::Rule("REVIEW_TARGET_MISMATCH", missing_attachment_details(id, check.manifest));
    let id = reference
        .as_str()
        .or_else(|| reference["artifact_id"].as_str())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| mismatch(None))?;
    let Some(sha) = reference.get("sha256") else {
        return Err(mismatch(Some(id)));
    };
    let entry = match attachment(db, check.scope, id, sha).await {
        Ok(entry) => entry,
        Err(Fault::Store(error)) => return Err(Fault::Store(error)),
        Err(Fault::Rule(..)) => return Err(mismatch(Some(id))),
    };
    let owned = entry.details.get("workspace_reference").is_none()
        && entry.details["evidence_class"] == "reviewer_report"
        && entry.details["target_manifest_id"] == check.manifest
        && entry.details["author"] == check.principal
        && entry.details["author_session_id"] == check.session;
    if !owned {
        return Err(Fault::Rule(
            "REVIEW_TARGET_MISMATCH",
            non_target_attachment_details(id, &entry.details, check.manifest),
        ));
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
pub struct Attachment {
    pub details: Value,
}

#[derive(sqlx::FromRow)]
pub struct Publication {
    pub session: String,
    pub principal: String,
    pub(crate) description: Option<String>,
}

impl Publication {
    pub fn names_build(&self, build: &str) -> bool {
        self.description
            .as_deref()
            .is_some_and(|description| names_build(description, build))
    }
}

pub async fn original_publication(
    db: &mut PgConnection,
    scope: AttachmentScope<'_>,
    id: &str,
    sha: &Value,
) -> Result<Option<Publication>, Fault> {
    let hash = exact_sha(sha).map_err(Fault::code)?;
    Ok(
        sqlx::query_as(include_str!("original_attachment_publication.sql"))
            .bind(scope.project)
            .bind(scope.task)
            .bind(id)
            .bind(hash)
            .fetch_optional(db)
            .await?,
    )
}

pub async fn attachment(
    db: &mut PgConnection,
    scope: AttachmentScope<'_>,
    id: &str,
    sha: &Value,
) -> Result<Attachment, Fault> {
    let hash = exact_sha(sha).map_err(Fault::code)?;
    let objects_lock = if scope.write { " FOR SHARE OF o,r" } else { "" };
    let attachment_lock = if scope.write { " FOR SHARE OF a" } else { "" };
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
    if let Some(found) = sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(scope.project)
        .bind(scope.task)
        .bind(id)
        .bind(hash)
        .fetch_optional(&mut *db)
        .await?
    {
        return Ok(found);
    }
    external_reference_attachment(db, scope, id, hash).await
}

async fn load_external_row(
    db: &mut PgConnection,
    scope: AttachmentScope<'_>,
    id: &str,
) -> Result<Option<(String, Option<String>, bool, Value)>, Fault> {
    let row = if scope.write {
        sqlx::query(
            "SELECT a.availability, encode(a.sha256, 'hex') AS sha256, a.unlinked, a.details \
             FROM checklist.attachments a \
             WHERE a.project_id=$1 AND a.task_id=$2 AND a.id=$3 AND a.mode='external_reference' \
             FOR SHARE OF a",
        )
        .bind(scope.project).bind(scope.task).bind(id).fetch_optional(db).await?
    } else {
        sqlx::query(
            "SELECT a.availability, encode(a.sha256, 'hex') AS sha256, a.unlinked, a.details \
             FROM checklist.attachments a \
             WHERE a.project_id=$1 AND a.task_id=$2 AND a.id=$3 AND a.mode='external_reference'",
        )
        .bind(scope.project).bind(scope.task).bind(id).fetch_optional(db).await?
    };
    let Some(row) = row else { return Ok(None); };
    Ok(Some((row.try_get("availability")?, row.try_get("sha256")?, row.try_get("unlinked")?, row.try_get("details")?)))
}

async fn external_reference_attachment(
    db: &mut PgConnection,
    scope: AttachmentScope<'_>,
    id: &str,
    hash: &str,
) -> Result<Attachment, Fault> {
    let Some((availability, recorded_sha, unlinked, details)) = load_external_row(db, scope, id).await? else {
        return Err(Fault::stale_evidence(
            "attachment_unavailable",
            json!({"attachment_id":id,"sha256":hash,"state":"available"}),
            json!({"state":"managed_original_not_matched"}),
            "Use the current managed attachment or verified external reference from this ticket and its exact digest.",
        ));
    };
    if unlinked || availability != "available" {
        let code = if availability == "changed" { "external_reference_changed" } else { "external_reference_unavailable" };
        return Err(Fault::stale_evidence(
            code, json!({"attachment_id":id,"sha256":hash,"state":"available"}),
            json!({"state":availability,"unlinked":unlinked}),
            "Changed or unavailable external references cannot prove a review; verify the file or attach a current managed copy.",
        ));
    }
    if recorded_sha.as_deref() != Some(hash) {
        return Err(Fault::stale_evidence(
            "external_reference_changed", json!({"attachment_id":id,"sha256":hash,"state":"available"}),
            json!({"state":"digest_mismatch","recorded_sha256":recorded_sha}),
            "Cited digest does not match the recorded external reference digest.",
        ));
    }
    let (workspace_id, root_fp) = validate_external_scope(&details, id, hash)?;
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.workspace_grants w \
         WHERE w.id=$1 AND w.project_id=$2 AND w.root_fingerprint=$3 AND w.revoked_at IS NULL)",
    ).bind(workspace_id).bind(scope.project).bind(root_fp.as_bytes()).fetch_one(db).await?;
    if !active {
        return Err(Fault::stale_evidence(
            "external_reference_unavailable",
            json!({"attachment_id":id,"sha256":hash,"workspace_id":workspace_id,"state":"active_workspace_grant"}),
            json!({"state":"workspace_scope_inactive"}),
            "External reference workspace scope is inactive or revoked and cannot prove a review.",
        ));
    }
    Ok(Attachment { details })
}

fn validate_external_scope<'a>(details: &'a Value, id: &str, hash: &str) -> Result<(&'a str, Digest), Fault> {
    if matches!(details["inspection_status"].as_str(), Some("changed" | "missing" | "unavailable" | "failed")) {
        let code = if details["inspection_status"] == "changed" { "external_reference_changed" } else { "external_reference_unavailable" };
        return Err(Fault::stale_evidence(
            code,
            json!({"attachment_id":id,"sha256":hash,"inspection_status":"verified"}),
            json!({"inspection_status":details["inspection_status"]}),
            "Failed or changed external inspection cannot prove a review.",
        ));
    }
    let wref = &details["workspace_reference"];
    let verified = wref["verified_host_scope"] == true;
    let ws_id = wref["workspace_id"].as_str().filter(|s| !s.is_empty());
    let rel = wref["relative_path"]
        .as_str()
        .filter(|p| checklist_domain::clean_external_relative_path(p));
    let fp: Option<Digest> = serde_json::from_value(wref["root_fingerprint"].clone()).ok();
    match (verified, ws_id, rel, fp) {
        (true, Some(ws), Some(_), Some(fp)) => Ok((ws, fp)),
        _ => Err(Fault::stale_evidence(
            "external_reference_unverified",
            json!({"attachment_id":id,"sha256":hash,"verified_host_scope":true}),
            json!({"state":"unverified_workspace_scope"}),
            "External reference requires verified host workspace scope and a clean relative path.",
        )),
    }
}

fn names_build(description: &str, build: &str) -> bool {
    description.match_indices(build).any(|(start, named)| {
        identifier_boundary(description[..start].chars().rev())
            && identifier_boundary(description[start + named.len()..].chars())
    })
}

fn identifier_boundary(mut adjacent: impl Iterator<Item = char>) -> bool {
    match adjacent.next() {
        Some(character) if identifier_character(character) => false,
        Some('.' | ':' | '/') => adjacent
            .find(|character| !matches!(character, '.' | ':' | '/'))
            .is_none_or(|character| !identifier_character(character)),
        _ => true,
    }
}

fn identifier_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '-' | '_' | '+')
}

pub async fn published_upload(
    db: &mut PgConnection,
    scope: AttachmentScope<'_>,
    actor: &checklist_store_projects::Actor,
    upload: sqlx::types::Uuid,
    hash: checklist_domain::identity::Digest,
    bytes: usize,
) -> Result<(String, sqlx::types::Uuid, Value), Fault> {
    sqlx::query_as(include_str!("report_upload.sql"))
        .bind(upload)
        .bind(scope.project)
        .bind(scope.task)
        .bind(&actor.principal)
        .bind(&actor.issuer)
        .bind(actor.generation)
        .bind(hash.as_bytes())
        .bind(i64::try_from(bytes).map_err(|_| checklist_store_core::Error::InvalidInput)?)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| {
            Fault::stale_evidence(
                "report_upload_unavailable",
                json!({"upload_id":upload,"sha256":hash,"state":"published"}),
                json!({"state":"published_original_not_matched"}),
                "Upload and commit the report again for this review attempt.",
            )
        })
}


pub fn ensure_report_binding(
    current: &Value,
    attempt: &str,
    manifest: &str,
    object: sqlx::types::Uuid,
    title: &str,
    measures: Option<&Value>,
) -> Result<(), Fault> {
    if let Some(previous) = current["review_attempt_id"].as_str()
        && (previous != attempt
            || current["target_manifest_id"] != manifest
            || current["review_object_id"] != json!(object)
            || current["description"] != title
            || current.get("measures") != measures)
    {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "evidence_attachment_tests.rs"]
mod tests;
