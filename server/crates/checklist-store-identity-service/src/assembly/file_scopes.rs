//! Verify the admitted machine's signed file scope evidence before taking work locks.
use super::CredentialIdentity;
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
pub use batch::claim_requests;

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
        .is_some_and(|files| RequestedFile::parse_list(files).is_err())
    {
        return Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({
                "field":"file_scopes","expected":"array of {path, access: read|write} objects"
            }),
        ));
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

#[derive(Default)]
pub struct Verification {
    pub(super) files: Vec<Option<VerifiedFiles>>,
    pub(super) refusal: Option<&'static str>,
}

impl Verification {
    fn refused(reason: &'static str) -> Self {
        Self {
            files: Vec::new(),
            refusal: Some(reason),
        }
    }
    fn invalid() -> Self {
        Self::refused("file_scope_proof_invalid")
    }
}

pub async fn verify_if_present(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    (project, method, args): (&str, &'static str, &Value),
    admission: (&str, Option<&str>),
    files: Option<(&Origin, &Value)>,
) -> Result<Verification, Error> {
    let Some((origin, proof)) = files else {
        return Ok(Verification::default());
    };
    let request = Request {
        project,
        method,
        args,
        admission,
        origin,
        proof,
    };
    if subject.audience != Audience::Agent || !request.supported() {
        return Ok(Verification::invalid());
    }
    let Ok(proof) = SignedFileScopes::parse(request.proof) else {
        return Ok(Verification::invalid());
    };
    let Some(groups) = request.groups(db).await? else {
        return Ok(Verification::invalid());
    };
    if !matches(&groups, &proof) {
        return Ok(Verification::invalid());
    }
    let binding: Option<Binding> = sqlx::query_as(include_str!("file_scope_binding.sql"))
        .bind(subject.id.as_str())
        .bind(subject.generation)
        .bind(request.project)
        .bind(&proof.report.binding.workspace_id)
        .bind(proof.report.binding.root_fingerprint.as_bytes())
        .fetch_optional(&mut *db)
        .await?;
    let Some(binding) = binding else {
        return Ok(batch::classify_missing_binding(db, subject, request.project).await?);
    };
    Ok(
        match binding.authenticate(subject, request, proof, groups) {
            Ok(files) => Verification {
                files,
                refusal: None,
            },
            Err(reason) => Verification::refused(reason),
        },
    )
}

impl Request<'_> {
    fn supported(&self) -> bool {
        matches!(
            self.method,
            "work_claim"
                | "work_checkpoint"
                | "work_scope_adjust"
                | "work_takeover"
                | "work_delegate"
                | "work_handoff_offer"
                | "batch_prepare"
                | "batch_claim"
        )
    }

    async fn groups(&self, db: &mut PgConnection) -> Result<Option<Vec<Vec<Access>>>, Error> {
        Ok(match self.method {
            "batch_prepare" => self.args["tasks"].as_array().and_then(|tasks| {
                tasks
                    .iter()
                    .map(|task| requested_access(task.get("file_scopes")))
                    .collect()
            }),
            "batch_claim" => self.frozen_groups(db).await?,
            _ => requested_access(self.args.get("file_scopes")).map(|files| vec![files]),
        })
    }

    async fn frozen_groups(
        &self,
        db: &mut PgConnection,
    ) -> Result<Option<Vec<Vec<Access>>>, Error> {
        let Some(batch) = self.args["batch_id"].as_str() else {
            return Ok(None);
        };
        Ok(batch::frozen_scopes(db, self.project, batch)
            .await?
            .map(|groups| {
                groups
                    .into_iter()
                    .map(|scopes| scopes.into_iter().map(|scope| scope.access).collect())
                    .collect()
            }))
    }
}

fn requested_access(files: Option<&Value>) -> Option<Vec<Access>> {
    files.map_or_else(
        || Some(Vec::new()),
        |value| {
            RequestedFile::parse_list(value)
                .ok()
                .map(|files| files.into_iter().map(|file| file.access).collect())
        },
    )
}

fn matches(groups: &[Vec<Access>], proof: &SignedFileScopes) -> bool {
    !proof.report.files.is_empty()
        && absolute(&proof.report.root)
        && fleet_workspace_storage(&proof.report.storage)
        && groups
            .iter()
            .flatten()
            .copied()
            .eq(proof.report.files.iter().map(|scope| scope.access))
}

impl Binding {
    fn authenticate(
        &self,
        subject: &CredentialIdentity,
        request: Request<'_>,
        proof: SignedFileScopes,
        groups: Vec<Vec<Access>>,
    ) -> Result<Vec<Option<VerifiedFiles>>, &'static str> {
        let invalid = || "file_scope_proof_invalid";
        let reported = &proof.report.binding;
        if reported.session_id != subject.id.as_str()
            || reported.session_generation != subject.generation
            || reported.workspace_revision != self.workspace_revision
        {
            return Err(invalid());
        }
        let envelope = self.envelope(&request, &proof).ok_or_else(invalid)?;
        PublicKey::from_sec1(&self.key)
            .and_then(|key| key.verify(&envelope, &proof.signature))
            .map_err(|_| invalid())?;
        let expiry = OffsetDateTime::parse(&proof.expires_at, &Rfc3339).map_err(|_| invalid())?;
        if expiry <= self.now {
            return Err("file_scope_proof_expired");
        }
        if expiry > self.now + Duration::seconds(60) {
            return Err(invalid());
        }
        let expires = expiry.unix_timestamp();
        let report = proof.report;
        let root_fingerprint = report
            .binding
            .root_fingerprint
            .as_bytes()
            .try_into()
            .map_err(|_| invalid())?;
        let mut files = report.files.into_iter();
        groups
            .into_iter()
            .map(|group| {
                verify_group(
                    VerifiedHostFiles {
                        workspace: report.binding.workspace_id.clone(),
                        workspace_revision: self.workspace_revision,
                        root_fingerprint,
                        session: subject.id.as_str().into(),
                        generation: subject.generation,
                        storage: &report.storage,
                        root: &report.root,
                        files: files.by_ref().take(group.len()).collect(),
                    },
                    expires,
                )
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(invalid)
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
    VerifiedFiles::from_verified_host(group)
        .ok()
        .map(|verified| Some(verified.with_expiry(expires)))
}
