//! Exact managed attachment lookups shared by evidence validators.
use crate::validation::exact_sha;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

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
    let mismatch = |id: Option<&str>| {
        Fault::Rule(
            "REVIEW_TARGET_MISMATCH",
            json!({"field": "evidence_refs", "artifact_id": id, "manifest_id": check.manifest}),
        )
    };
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
    let owned = entry.details["evidence_class"] == "reviewer_report"
        && entry.details["target_manifest_id"] == check.manifest
        && entry.details["author"] == check.principal
        && entry.details["author_session_id"] == check.session;
    if !owned {
        return Err(mismatch(Some(id)));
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
    description: Option<String>,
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
    sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(scope.project)
        .bind(scope.task)
        .bind(id)
        .bind(hash)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| {
            Fault::stale_evidence(
                "attachment_unavailable",
                json!({"attachment_id":id,"sha256":hash,"state":"available"}),
                json!({"state":"managed_original_not_matched"}),
                "Use the current managed attachment from this ticket and its exact digest.",
            )
        })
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
mod tests {
    use super::names_build;

    #[test]
    fn only_complete_build_identifiers_qualify() {
        for description in [
            "Build v1.2. Verified.",
            "[v1.2]",
            "v1.2",
            "Build: v1.2, passed",
            "v1.2... passed",
        ] {
            assert!(names_build(description, "v1.2"), "{description}");
        }
        for description in [
            "Build v1.20",
            "Build v1.2.3",
            "pre-v1.2",
            "v1.2_release",
            "v1.2/other",
            "v1.2+build.4",
            "v1.2..next",
            "prefix::v1.2",
        ] {
            assert!(!names_build(description, "v1.2"), "{description}");
        }
    }
}
