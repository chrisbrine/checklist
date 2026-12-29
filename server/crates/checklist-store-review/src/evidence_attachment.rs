//! Exact managed and verified external-reference attachment lookups shared by evidence validators.
use crate::evidence_attachment_batch::PrefetchedAttachments;
use crate::validation::exact_sha;
use checklist_domain::review::names_build;
#[cfg(test)]
use checklist_store_core::evidence_mismatch::validate_external_scope;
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
    c: ReviewerReportScope<'_>,
    r: &Value,
) -> Result<(), Fault> {
    let ids: Vec<&str> = r
        .as_str()
        .or_else(|| r["artifact_id"].as_str())
        .filter(|v| !v.is_empty())
        .into_iter()
        .collect();
    PrefetchedAttachments::load(db, c.scope, &ids)
        .await?
        .verify_reviewer_report(c, r)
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
            .is_some_and(|d| names_build(d, build))
    }
}

macro_rules! binds { ($q:expr, $($v:expr),+ $(,)?) => { $q$(.bind($v))+ }; }

pub async fn original_publication(
    db: &mut PgConnection,
    s: AttachmentScope<'_>,
    id: &str,
    sha: &Value,
) -> Result<Option<Publication>, Fault> {
    let hash = exact_sha(sha).map_err(Fault::code)?;
    let q = sqlx::query_as(include_str!("original_attachment_publication.sql"));
    Ok(binds!(q, s.project, s.task, id, hash)
        .fetch_optional(db)
        .await?)
}

pub async fn attachment(
    db: &mut PgConnection,
    s: AttachmentScope<'_>,
    id: &str,
    sha: &Value,
) -> Result<Attachment, Fault> {
    exact_sha(sha).map_err(Fault::code)?;
    PrefetchedAttachments::load(db, s, &[id])
        .await?
        .resolve(id, sha)
}

pub async fn published_upload(
    db: &mut PgConnection,
    s: AttachmentScope<'_>,
    actor: &checklist_store_projects::Actor,
    upload: sqlx::types::Uuid,
    hash: checklist_domain::identity::Digest,
    bytes: usize,
) -> Result<(String, sqlx::types::Uuid, Value), Fault> {
    let len = i64::try_from(bytes).map_err(|_| checklist_store_core::Error::InvalidInput)?;
    let q = sqlx::query_as(include_str!("report_upload.sql"));
    let q = binds!(
        q,
        upload,
        s.project,
        s.task,
        &actor.principal,
        &actor.issuer
    );
    let row = binds!(q, actor.generation, hash.as_bytes(), len)
        .fetch_optional(db)
        .await?;
    row.ok_or_else(|| {
        let exp = json!({"upload_id":upload,"sha256":hash,"state":"published"});
        let act = json!({"state":"published_original_not_matched"});
        Fault::stale_evidence(
            "report_upload_unavailable",
            exp,
            act,
            "Upload and commit the report again for this review attempt.",
        )
    })
}

pub fn ensure_report_binding(
    cur: &Value,
    attempt: &str,
    manifest: &str,
    object: sqlx::types::Uuid,
    title: &str,
    measures: Option<&Value>,
) -> Result<(), Fault> {
    let oid = object.to_string();
    let ok = checklist_domain::review_findings::report_binding_matches(
        cur, attempt, manifest, &oid, title, measures,
    );
    ok.then_some(())
        .ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))
}

#[cfg(test)]
#[path = "evidence_attachment_tests.rs"]
mod tests;
