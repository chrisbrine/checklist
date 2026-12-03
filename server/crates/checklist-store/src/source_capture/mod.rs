//! Publication and review checks for a machine's verified source object.

mod archive;

pub use archive::{ArchiveHold, VerifiedArchive, hold_record, load_record};

use crate::{
    Error,
    admission::{CommandId, CommandOutcome, ReceiptBody, Terminal, TransactionWork},
    identity::{AgentAction, IdentityService, Mutation},
    projects::ReadError,
};
use checklist_domain::identity::{
    Audience, Digest, Envelope, Origin, Permission, PublicKey, Signature, decode_secret,
    identifier_valid,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub const METHOD: &str = "source_capture_register";
pub const FORMAT: &str = "checklist-source/1";
pub const ACTION: AgentAction = AgentAction {
    method: METHOD,
    capability: "work_submit",
    role: "worker",
    permission: Permission::Write,
};

struct Target {
    task: String,
    attempt: String,
    ticket_revision: i64,
    attempt_revision: i64,
    workspace: String,
    root_fingerprint: Digest,
    object: Uuid,
    version: i64,
    bytes: i64,
    archive_sha: Digest,
    source_sha: Digest,
    capture: Value,
}

impl Target {
    fn parse(report: &Value) -> Result<Self, Error> {
        exact_fields(
            report,
            &[
                "task_id",
                "attempt_id",
                "ticket_revision",
                "attempt_revision",
                "workspace_id",
                "root_fingerprint",
                "object_id",
                "object_version",
                "capture",
            ],
        )?;
        let capture = &report["capture"];
        exact_fields(
            capture,
            &[
                "bytes",
                "archive_sha256",
                "sha256",
                "base_revision",
                "index_sha256",
                "git_path",
                "git_version",
                "instruction_refs",
            ],
        )?;
        let meta = |key: &str| {
            capture[key]
                .as_str()
                .filter(|text| {
                    !text.is_empty() && text.len() <= 1024 && !text.chars().any(char::is_control)
                })
                .ok_or(Error::InvalidInput)
        };
        let base = &capture["base_revision"];
        if (!base.is_null()
            && !base.as_str().is_some_and(|head| {
                matches!(head.len(), 40 | 64)
                    && head
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            }))
            || !meta("git_path")?.starts_with('/')
            || !meta("git_version")?.starts_with("git version ")
        {
            return Err(Error::InvalidInput);
        }
        let _: Digest = sha(&capture["index_sha256"])?;
        let source_sha = sha(&capture["sha256"])?;
        let object = uuid(&report["object_id"])?;
        let refs = normalize_instructions(&capture["instruction_refs"], object, source_sha)?;
        let mut capture = capture.clone();
        capture["instruction_refs"] = refs;
        let bytes = positive(&capture["bytes"])?;
        if bytes as u64 > checklist_objects::versions::MAX_OBJECT_BYTES {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            task: id(&report["task_id"])?,
            attempt: id(&report["attempt_id"])?,
            ticket_revision: positive(&report["ticket_revision"])?,
            attempt_revision: positive(&report["attempt_revision"])?,
            workspace: id(&report["workspace_id"])?,
            root_fingerprint: sha(&report["root_fingerprint"])?,
            object,
            version: positive(&report["object_version"])?,
            bytes,
            archive_sha: sha(&capture["archive_sha256"])?,
            source_sha,
            capture,
        })
    }
}

struct Proof {
    command: Uuid,
    nonce: String,
    origin: String,
    expires_at: String,
    expires: OffsetDateTime,
    payload: Digest,
    signature: Signature,
}

/// A signed registration. The command dispatcher runs `apply` with its
/// project-work preparation, before issuer, grant and command locks.
pub struct Registration {
    project: String,
    session: String,
    generation: i64,
    target: Target,
    proof: Proof,
}

impl Registration {
    pub async fn new(
        identity: &IdentityService,
        origin: &Origin,
        access: &str,
        project: &str,
        args: &Value,
        mutation: &Mutation<'_>,
    ) -> Result<Self, ReadError> {
        if mutation.signature.is_some() {
            return Err(Error::Unauthorized.into());
        }
        exact_fields(args, &["report", "expires_at", "signature"])?;
        let target = Target::parse(&args["report"])?;
        let expires_at = args["expires_at"]
            .as_str()
            .filter(|date| date.len() == 20 && date.ends_with('Z'))
            .ok_or(Error::InvalidInput)?;
        let expires =
            OffsetDateTime::parse(expires_at, &Rfc3339).map_err(|_| Error::InvalidInput)?;
        let nonce = mutation
            .admission
            .and_then(|proof| proof.strip_prefix("v1."))
            .filter(|nonce| decode_secret::<32>(nonce).is_ok())
            .ok_or(Error::AdmissionRequired)?;
        let proof = Proof {
            command: mutation.command_id.parse::<CommandId>()?.as_uuid(),
            nonce: nonce.into(),
            origin: origin.as_str().into(),
            expires_at: expires_at.into(),
            expires,
            payload: Digest::canonical(&args["report"]).map_err(|_| Error::InvalidInput)?,
            signature: Signature::parse(args["signature"].as_str().ok_or(Error::InvalidInput)?)
                .map_err(|_| Error::InvalidInput)?,
        };
        let subject = identity.authenticate(access, Audience::Agent).await?;
        Ok(Self {
            project: project.into(),
            session: subject.issuer_id().into(),
            generation: subject.generation(),
            target,
            proof,
        })
    }

    pub async fn apply(
        &self,
        db: &mut PgConnection,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        let terminal = match self.publish(db).await {
            Ok(data) => Terminal::Success(ReceiptBody::Inline(data)),
            Err(ReadError::Rule(code, details)) => Terminal::Failure {
                code: code.into(),
                body: Some(ReceiptBody::Inline(details)),
            },
            Err(ReadError::Auth(error)) => return Err(error.into()),
        };
        Ok(TransactionWork::new(CommandOutcome::Complete(terminal)))
    }

    async fn publish(&self, db: &mut PgConnection) -> Result<Value, ReadError> {
        let target = &self.target;
        let revision: Option<i64> = sqlx::query_scalar(
            "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 AND id=$2
             AND NOT purged AND NOT trashed AND active_attempt_id=$3 FOR SHARE",
        )
        .bind(&self.project)
        .bind(&target.task)
        .bind(&target.attempt)
        .fetch_optional(&mut *db)
        .await?;
        if revision != Some(target.ticket_revision) {
            return Err(rule("STALE_CLAIM"));
        }
        let binding: Binding = sqlx::query_as(include_str!("binding.sql"))
            .bind(&self.project)
            .bind(&self.session)
            .bind(self.generation)
            .bind(&target.task)
            .bind(&target.attempt)
            .bind(target.attempt_revision)
            .bind(&target.workspace)
            .bind(target.root_fingerprint.as_bytes())
            .fetch_optional(&mut *db)
            .await?
            .ok_or_else(|| rule("STALE_CLAIM"))?;
        self.verify(&binding)?;
        let current: Option<Uploaded> = sqlx::query_as(include_str!("uploaded.sql"))
            .bind(target.object)
            .bind(&self.project)
            .bind(&target.task)
            .bind(&self.session)
            .bind(self.generation)
            .bind(target.version)
            .bind(target.bytes)
            .bind(target.archive_sha.as_bytes())
            .bind(target.ticket_revision)
            .fetch_optional(&mut *db)
            .await?;
        let Some(object) = current else {
            return Err(rule("EVIDENCE_STALE"));
        };
        if checklist_objects::versions::removing(db, target.object)
            .await
            .map_err(object_error)?
        {
            return Err(rule("EVIDENCE_STALE"));
        }

        let capture_id = target.object.to_string();
        let archive_attachment_id = capture_id.as_str();
        let existing: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.workflow_records WHERE id=$1)",
        )
        .bind(&capture_id)
        .fetch_one(&mut *db)
        .await?;
        if existing {
            return Err(rule("CONFLICT"));
        }
        let mut record = target.capture.clone();
        record["format"] = json!(FORMAT);
        record["archive_object_id"] = json!(target.object);
        record["archive_attachment_id"] = json!(archive_attachment_id);
        record["archive_object_version"] = json!(object.version);
        record["workspace_id"] = json!(target.workspace);
        record["root_fingerprint"] = json!(target.root_fingerprint);
        record["machine_id"] = json!(binding.machine);
        record["machine_generation"] = json!(binding.machine_generation);
        record["workspace_revision"] = json!(binding.workspace_revision);
        record["session_id"] = json!(self.session);
        record["authorization_generation"] = json!(self.generation);
        record["attestation_command_id"] = json!(self.proof.command);
        record["attestor_fingerprint"] = json!(
            PublicKey::from_sec1(&binding.key)
                .map_err(Error::from)?
                .fingerprint()
        );

        sqlx::query(
            "INSERT INTO checklist.workflow_records
             (id,project_id,task_id,family,revision,parent_id,state,actor,created_at,details)
             VALUES($1,$2,$3,'source_capture',1,$4,'verified',$5,statement_timestamp(),$6)",
        )
        .bind(&capture_id)
        .bind(&self.project)
        .bind(&target.task)
        .bind(&target.attempt)
        .bind(&binding.principal)
        .bind(&record)
        .execute(&mut *db)
        .await?;
        sqlx::query(
            "INSERT INTO checklist.attachments
             (project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,created_at,details)
             VALUES($1,$2,1,$3,$2,'source.checklist','managed','available',$4,$5,statement_timestamp(),
                jsonb_build_object('author',$6::text,'author_session_id',$7::text,'origin','worker'))",
        ).bind(&self.project).bind(archive_attachment_id).bind(&target.task)
            .bind(target.archive_sha.as_bytes()).bind(target.bytes)
            .bind(&binding.principal).bind(&self.session).execute(&mut *db).await?;
        sqlx::query(
            "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
             VALUES($1,'attachment',$2,'original',$3,$4,true)",
        ).bind(target.object).bind(archive_attachment_id).bind(&self.project).bind(&target.task)
            .execute(&mut *db).await?;
        Ok(json!({"capture_id":capture_id,"sha256":target.source_sha,
            "archive_attachment_id":archive_attachment_id,"archive_object_version":object.version,
            "archive_sha256":target.archive_sha}))
    }

    fn verify(&self, binding: &Binding) -> Result<(), ReadError> {
        if self.proof.expires <= binding.now
            || self.proof.expires > binding.now + Duration::seconds(60)
        {
            return Err(rule("SOURCE_ATTESTATION_REFUSED"));
        }
        let envelope = Envelope {
            v: 1,
            purpose: "source_capture".into(),
            server_id: binding.server_id,
            incarnation: binding.incarnation,
            origin: self.proof.origin.clone(),
            issuer_id: binding.machine.clone(),
            issuer_generation: binding.machine_generation.to_string(),
            challenge_id: self.proof.command,
            challenge_nonce: self.proof.nonce.clone(),
            expires_at: self.proof.expires_at.clone(),
            method: METHOD.into(),
            project_id: Some(self.project.clone()),
            command_id: self.proof.command,
            payload_sha256: self.proof.payload,
        };
        PublicKey::from_sec1(&binding.key)
            .and_then(|key| key.verify(&envelope, &self.proof.signature))
            .map_err(|_| rule("SOURCE_ATTESTATION_REFUSED"))
    }
}

#[derive(sqlx::FromRow)]
struct Binding {
    server_id: Uuid,
    incarnation: Uuid,
    now: OffsetDateTime,
    principal: String,
    machine: String,
    machine_generation: i64,
    workspace_revision: i64,
    key: Vec<u8>,
}

#[derive(sqlx::FromRow)]
struct Uploaded {
    version: i64,
}

fn rule(code: &'static str) -> ReadError {
    ReadError::Rule(code, json!({}))
}

fn object_error(error: checklist_objects::versions::Error) -> ReadError {
    match error {
        checklist_objects::versions::Error::Store(error) => error.into(),
        _ => rule("EVIDENCE_STALE"),
    }
}

fn exact_fields(value: &Value, fields: &[&str]) -> Result<(), Error> {
    if value.as_object().is_some_and(|object| {
        object.len() == fields.len() && fields.iter().all(|field| object.contains_key(*field))
    }) {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

fn normalize_instructions(input: &Value, object: Uuid, source_sha: Digest) -> Result<Value, Error> {
    let refs = input.as_array().ok_or(Error::InvalidInput)?;
    if input.to_string().len() > 32 * 1024 {
        return Err(Error::InvalidInput);
    }
    let mut result = Vec::with_capacity(refs.len());
    let mut previous = None;
    for item in refs {
        let path = relative(&item["path"])?;
        if previous.is_some_and(|previous| path <= previous)
            || !matches!(path.rsplit('/').next(), Some("AGENTS.md" | "CLAUDE.md"))
        {
            return Err(Error::InvalidInput);
        }
        previous = Some(path);
        let _: Digest = sha(&item["sha256"])?;
        if item["link_chain"].is_null() {
            exact_fields(item, &["path", "sha256"])?;
        } else {
            exact_fields(item, &["path", "sha256", "resolved_path", "link_chain"])?;
            relative(&item["resolved_path"])?;
            let chain = item["link_chain"].as_array().ok_or(Error::InvalidInput)?;
            if chain.is_empty() || chain.len() > 32 || chain[0]["path"] != path {
                return Err(Error::InvalidInput);
            }
            for hop in chain {
                exact_fields(hop, &["path", "target", "sha256"])?;
                relative(&hop["path"])?;
                let target = hop["target"]
                    .as_str()
                    .filter(|target| {
                        !target.is_empty()
                            && target.len() <= 1024
                            && !target.starts_with('/')
                            && !target.contains(['\\', ':'])
                            && !target.chars().any(char::is_control)
                    })
                    .ok_or(Error::InvalidInput)?;
                if sha(&hop["sha256"])? != Digest::hash(target.as_bytes()) {
                    return Err(Error::InvalidInput);
                }
            }
        }
        let mut item = item.clone();
        item["source_capture_id"] = json!(object);
        item["source_sha256"] = json!(source_sha);
        result.push(item);
    }
    Ok(json!(result))
}

fn relative(value: &Value) -> Result<&str, Error> {
    value
        .as_str()
        .filter(|path| {
            !path.is_empty()
                && path.len() <= 1024
                && !path.contains(['\\', ':'])
                && !path.chars().any(char::is_control)
                && !path.split('/').any(|part| {
                    matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git")
                })
        })
        .ok_or(Error::InvalidInput)
}

fn id(value: &Value) -> Result<String, Error> {
    value
        .as_str()
        .filter(|id| identifier_valid(id))
        .map(str::to_owned)
        .ok_or(Error::InvalidInput)
}

fn positive(value: &Value) -> Result<i64, Error> {
    value
        .as_i64()
        .filter(|value| (1..=9_007_199_254_740_991).contains(value))
        .ok_or(Error::InvalidInput)
}

fn uuid(value: &Value) -> Result<Uuid, Error> {
    let value = value.as_str().ok_or(Error::InvalidInput)?;
    let uuid = Uuid::parse_str(value).map_err(|_| Error::InvalidInput)?;
    if uuid.is_nil() || uuid.to_string() != value {
        return Err(Error::InvalidInput);
    }
    Ok(uuid)
}

fn sha(value: &Value) -> Result<Digest, Error> {
    serde_json::from_value(value.clone()).map_err(|_| Error::InvalidInput)
}

/// Require the source fingerprint as well as the ID at submission. Imported
/// descriptors keep their previous exact-ID behavior.
pub fn validate_submission(reference: &Value, record: &Value) -> Result<(), ReadError> {
    if record["format"] == FORMAT {
        if exact_fields(reference, &["capture_id", "sha256"]).is_err() {
            return Err(rule("INVALID_INPUT"));
        }
        if reference["sha256"] != record["sha256"]
            || reference["capture_id"] != record["capture_id"]
        {
            return Err(rule("EVIDENCE_STALE"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_reference_requires_the_registered_digest() {
        let record =
            json!({"format":FORMAT, "capture_id":"capture", "sha256":Digest::hash(b"source")});
        let mut reference = json!({"capture_id":"capture"});
        assert!(matches!(
            validate_submission(&reference, &record),
            Err(ReadError::Rule("INVALID_INPUT", _))
        ));
        reference["sha256"] = json!(Digest::hash(b"different source"));
        assert!(matches!(
            validate_submission(&reference, &record),
            Err(ReadError::Rule("EVIDENCE_STALE", _))
        ));
        reference["sha256"] = record["sha256"].clone();
        validate_submission(&reference, &record).unwrap();
        validate_submission(&json!({"capture_id":"old-capture"}), &json!({})).unwrap();
    }

    #[test]
    fn signed_revisions_cannot_round_to_a_different_integer() {
        let max_exact = 9_007_199_254_740_991_i64;
        assert_eq!(positive(&json!(max_exact)).unwrap(), max_exact);
        assert!(positive(&json!(max_exact + 1)).is_err());
    }
}
