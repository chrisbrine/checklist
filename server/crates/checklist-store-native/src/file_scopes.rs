//! Verify the admitted machine's signed file scope evidence before taking work locks.
use checklist_domain::{
    authority::{
        Access, FILE_SCOPE_PURPOSE, FileScope, RequestedFile, SignedFileScopes, VerifiedFiles,
        VerifiedHostFiles, absolute, fleet_workspace_storage,
    },
    identity::{Audience, Envelope, Origin, PublicKey, decode_secret},
};
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

mod batch;
#[cfg(test)]
mod tests;

pub use batch::{batch_claim_requests, transfer_claim_requests};

const SUPPORTED: &str = concat!(
    "work_claim work_checkpoint work_scope_adjust work_takeover work_delegate ",
    "work_handoff_offer work_handoff_accept work_child_accept batch_prepare batch_claim"
);

#[derive(Clone, Copy)]
pub struct FileScopeSubject<'a> {
    pub id: &'a str,
    pub generation: i64,
    pub audience: Audience,
}

struct Request<'a> {
    pub project: &'a str,
    pub method: &'static str,
    pub args: &'a Value,
    pub admission: (&'a str, Option<&'a str>),
    pub origin: &'a Origin,
    pub proof: &'a Value,
}

/// The journal checks retained outcomes before this validates a fresh execution.
pub fn validate_fresh_file_scopes(args: &Value) -> Result<(), ReadError> {
    if args
        .get("file_scopes")
        .is_some_and(|f| RequestedFile::parse_list(f).is_err())
    {
        let d =
            json!({"field":"file_scopes","expected":"array of {path, access: read|write} objects"});
        return Err(ReadError::Rule("INVALID_INPUT", d));
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Binding {
    server_id: Uuid,
    incarnation: Uuid,
    now: OffsetDateTime,
    machine: String,
    machine_generation: i64,
    workspace_revision: i64,
    key: Vec<u8>,
}

const INVALID: &str = "file_scope_proof_invalid";

#[derive(Default)]
pub struct Verification {
    pub files: Vec<Option<VerifiedFiles>>,
    pub refusal: Option<&'static str>,
}

fn refused(reason: &'static str) -> Verification {
    Verification {
        files: Vec::new(),
        refusal: Some(reason),
    }
}

pub async fn verify_if_present(
    db: &mut PgConnection,
    subject: FileScopeSubject<'_>,
    (project, method, args): (&str, &'static str, &Value),
    admission: (&str, Option<&str>),
    files: Option<(&Origin, &Value)>,
) -> Result<Verification, Error> {
    let Some((origin, proof)) = files else {
        return Ok(Verification::default());
    };
    let req = Request {
        project,
        method,
        args,
        admission,
        origin,
        proof,
    };
    let Ok(proof) = SignedFileScopes::parse(req.proof) else {
        return Ok(refused(INVALID));
    };
    if subject.audience != Audience::Agent || !req.supported() {
        return Ok(refused(INVALID));
    }
    let Some(groups) = req
        .groups(db, subject)
        .await?
        .filter(|g| matches(g, &proof))
    else {
        return Ok(refused(INVALID));
    };
    let b = &proof.report.binding;
    let binding: Option<Binding> =
        sqlx::query_as(include_str!("file_scopes/file_scope_binding.sql"))
            .bind(subject.id)
            .bind(subject.generation)
            .bind(req.project)
            .bind(&b.workspace_id)
            .bind(b.root_fingerprint.as_bytes())
            .fetch_optional(&mut *db)
            .await?;
    let Some(binding) = binding else {
        return batch::classify_missing_binding(db, subject, req.project).await;
    };
    Ok(binding
        .authenticate(subject, req, proof, groups)
        .map_or_else(refused, |files| Verification {
            files,
            refusal: None,
        }))
}

impl Request<'_> {
    fn supported(&self) -> bool {
        SUPPORTED.split_ascii_whitespace().any(|m| m == self.method)
    }

    async fn groups(
        &self,
        db: &mut PgConnection,
        subject: FileScopeSubject<'_>,
    ) -> Result<Option<Vec<Vec<Access>>>, Error> {
        let groups = match self.method {
            "batch_prepare" => self.args["tasks"].as_array().and_then(|ts| {
                ts.iter()
                    .map(|t| requested_access(t.get("file_scopes")))
                    .collect()
            }),
            "batch_claim" => batch::frozen_access(db, self.project, self.args).await?,
            "work_handoff_accept" | "work_child_accept" => {
                batch::transfer_access(db, subject, self.method, self.project, self.args)
                    .await?
                    .map(|files| vec![files])
            }
            _ => requested_access(self.args.get("file_scopes")).map(|files| vec![files]),
        };
        Ok(groups)
    }
}

fn requested_access(files: Option<&Value>) -> Option<Vec<Access>> {
    let Some(value) = files else {
        return Some(Vec::new());
    };
    Some(
        RequestedFile::parse_list(value)
            .ok()?
            .into_iter()
            .map(|f| f.access)
            .collect(),
    )
}

fn matches(groups: &[Vec<Access>], proof: &SignedFileScopes) -> bool {
    let files = &proof.report.files;
    !files.is_empty()
        && absolute(&proof.report.root)
        && fleet_workspace_storage(&proof.report.storage)
        && groups
            .iter()
            .flatten()
            .copied()
            .eq(files.iter().map(|s| s.access))
}

impl Binding {
    fn authenticate(
        &self,
        subject: FileScopeSubject<'_>,
        request: Request<'_>,
        proof: SignedFileScopes,
        groups: Vec<Vec<Access>>,
    ) -> Result<Vec<Option<VerifiedFiles>>, &'static str> {
        let b = &proof.report.binding;
        if b.session_id != subject.id
            || b.session_generation != subject.generation
            || b.workspace_revision != self.workspace_revision
        {
            return Err(INVALID);
        }
        let envelope = self.envelope(&request, &proof).ok_or(INVALID)?;
        PublicKey::from_sec1(&self.key)
            .and_then(|key| key.verify(&envelope, &proof.signature))
            .map_err(|_| INVALID)?;
        let expiry = OffsetDateTime::parse(&proof.expires_at, &Rfc3339).map_err(|_| INVALID)?;
        if expiry <= self.now {
            return Err("file_scope_proof_expired");
        }
        if expiry > self.now + Duration::seconds(60) {
            return Err(INVALID);
        }
        let fp = b
            .root_fingerprint
            .as_bytes()
            .try_into()
            .map_err(|_| INVALID)?;
        let report = proof.report;
        let mut files = report.files.into_iter();
        let expires = expiry.unix_timestamp();
        groups
            .into_iter()
            .map(|group| {
                verify_group(
                    VerifiedHostFiles {
                        workspace: report.binding.workspace_id.clone(),
                        workspace_revision: self.workspace_revision,
                        root_fingerprint: fp,
                        session: subject.id.into(),
                        generation: subject.generation,
                        storage: &report.storage,
                        root: &report.root,
                        files: files.by_ref().take(group.len()).collect(),
                    },
                    expires,
                )
            })
            .collect::<Option<Vec<_>>>()
            .ok_or(INVALID)
    }

    fn envelope(&self, request: &Request<'_>, proof: &SignedFileScopes) -> Option<Envelope> {
        let _ = OffsetDateTime::parse(&proof.expires_at, &Rfc3339).ok()?;
        let command: Uuid = request.admission.0.parse().ok()?;
        let nonce = request.admission.1?.strip_prefix("v1.")?;
        decode_secret::<32>(nonce).ok()?;
        Some(Envelope {
            v: 1,
            purpose: FILE_SCOPE_PURPOSE.into(),
            server_id: self.server_id,
            incarnation: self.incarnation,
            origin: request.origin.as_str().into(),
            issuer_id: self.machine.clone(),
            issuer_generation: self.machine_generation.to_string(),
            challenge_id: command,
            challenge_nonce: nonce.into(),
            expires_at: proof.expires_at.clone(),
            method: request.method.into(),
            project_id: Some(request.project.into()),
            command_id: command,
            payload_sha256: proof.report.payload(request.args.as_object()?).ok()?,
        })
    }
}

fn verify_group(group: VerifiedHostFiles<'_>, expires: i64) -> Option<Option<VerifiedFiles>> {
    if group.files.is_empty() {
        return Some(None);
    }
    Some(Some(
        VerifiedFiles::from_verified_host(group)
            .ok()?
            .with_expiry(expires),
    ))
}
