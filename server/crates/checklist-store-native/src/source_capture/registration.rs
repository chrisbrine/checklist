//! Publication and review checks for a machine's verified source object.

use super::{FORMAT, exact_fields, id, object_error, positive, relative, rule, sha, uuid};

use checklist_domain::{identity::{Digest, Envelope, Origin, PublicKey, Signature, decode_secret}, source_capture::SourceRelevance};
use checklist_store_admission::{
    CommandOutcome, ReceiptBody, Terminal, TransactionWork, proof::CommandId,
};
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub const METHOD: &str = "source_capture_register";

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
        validate_capture(capture)?;
        let source_sha = sha(&capture["sha256"])?;
        let object = uuid(&report["object_id"])?;
        let refs = normalize_instructions(&capture["instruction_refs"], object, source_sha)?;
        let mut capture = capture.clone();
        capture["instruction_refs"] = refs;
        let bytes = positive(&capture["bytes"])?;
        if bytes as u64 > checklist_object_operations::versions::Kind::SourceCapture.max_bytes() {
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

pub struct PreparedRegistration {
    target: Target,
    proof: Proof,
}

impl PreparedRegistration {
    pub fn parse(
        origin: &Origin,
        args: &Value,
        command_id: &str,
        admission: Option<&str>,
    ) -> Result<Self, Error> {
        exact_fields(args, &["report", "expires_at", "signature"])?;
        let target = Target::parse(&args["report"])?;
        let expires_at = args["expires_at"]
            .as_str()
            .filter(|date| date.len() == 20 && date.ends_with('Z'))
            .ok_or(Error::InvalidInput)?;
        let expires =
            OffsetDateTime::parse(expires_at, &Rfc3339).map_err(|_| Error::InvalidInput)?;
        let nonce = admission
            .and_then(|proof| proof.strip_prefix("v1."))
            .filter(|nonce| decode_secret::<32>(nonce).is_ok())
            .ok_or(Error::AdmissionRequired)?;
        let proof = Proof {
            command: command_id.parse::<CommandId>()?.as_uuid(),
            nonce: nonce.into(),
            origin: origin.as_str().into(),
            expires_at: expires_at.into(),
            expires,
            payload: Digest::canonical(&args["report"]).map_err(|_| Error::InvalidInput)?,
            signature: Signature::parse(args["signature"].as_str().ok_or(Error::InvalidInput)?)
                .map_err(|_| Error::InvalidInput)?,
        };
        Ok(Self { target, proof })
    }

    pub fn bind(self, project: &str, session: &str, generation: i64) -> Registration {
        Registration {
            project: project.into(),
            session: session.into(),
            generation,
            target: self.target,
            proof: self.proof,
        }
    }
}

impl Registration {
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
        let (binding, acceptance_revision) = self.publication_binding(db).await?;
        let object = self.publication_object(db).await?;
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
        let record = self.publication_record(
            &binding,
            &object,
            archive_attachment_id,
            acceptance_revision,
        )?;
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
        let mut response = json!({"capture_id":capture_id,"sha256":target.source_sha,
            "archive_attachment_id":archive_attachment_id,"archive_object_version":object.version,"archive_sha256":target.archive_sha});
        if let Some(relevance) = target.capture.get("relevance") { response["relevance"] = relevance.clone(); }
        Ok(response)
    }

    async fn publication_binding(
        &self,
        db: &mut PgConnection,
    ) -> Result<(Binding, i64), ReadError> {
        let target = &self.target;
        let revisions: Option<(i64, i64)> = sqlx::query_as(
            "SELECT revision::bigint, COALESCE((details->>'acceptance_revision')::bigint,1)
             FROM checklist.tickets WHERE project_id=$1 AND id=$2
             AND NOT purged AND NOT trashed AND active_attempt_id=$3 FOR SHARE",
        )
        .bind(&self.project)
        .bind(&target.task)
        .bind(&target.attempt)
        .fetch_optional(&mut *db)
        .await?;
        let scope = (&self.project[..], &target.task[..], &target.attempt[..]);
        let caller = (&self.session[..], self.generation, &target.workspace[..]);
        let revs = (target.ticket_revision, target.attempt_revision);
        let Some((_, acceptance)) =
            revisions.filter(|(revision, _)| *revision == target.ticket_revision)
        else {
            return Err(super::stale_capture(db, scope, caller, revs).await);
        };
        let Some(binding): Option<Binding> = sqlx::query_as(include_str!("binding.sql"))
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
        else {
            return Err(super::stale_capture(db, scope, caller, revs).await);
        };
        self.verify(&binding)?;
        Ok((binding, acceptance))
    }
    async fn publication_object(&self, db: &mut PgConnection) -> Result<Uploaded, ReadError> {
        let target = &self.target;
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
            return Err(self.archive_unavailable("published_version_not_matched"));
        };
        if checklist_object_operations::versions::removing(db, target.object)
            .await
            .map_err(|error| object_error(error, target.object))?
        {
            return Err(self.archive_unavailable("removal_pending"));
        }

        Ok(object)
    }

    fn archive_unavailable(&self, state: &str) -> ReadError {
        let target = &self.target;
        super::stale(
            "archive_unavailable",
            json!({"object_id":target.object,"version":target.version,"sha256":target.archive_sha}),
            json!({"state":state}),
        )
    }
    fn publication_record(
        &self,
        binding: &Binding,
        object: &Uploaded,
        archive_attachment_id: &str,
        acceptance_revision: i64,
    ) -> Result<Value, ReadError> {
        let target = &self.target;
        let mut record = target.capture.clone();
        record["format"] = json!(FORMAT);
        record["acceptance_revision"] = json!(acceptance_revision);
        record["archive_object_id"] = json!(target.object);
        record["archive_attachment_id"] = json!(archive_attachment_id);
        record["archive_object_version"] = json!(object.version);
        record["workspace_id"] = json!(target.workspace);
        record["root_fingerprint"] = json!(target.root_fingerprint);
        record["machine_id"] = json!(binding.machine);
        record["machine_generation"] = json!(binding.machine_generation);
        record["workspace_revision"] = json!(binding.workspace_revision);
        record["binding_scope"] = json!(binding.binding_scope);
        record["proof_level"] = json!(binding.proof_level);
        record["session_id"] = json!(self.session);
        record["authorization_generation"] = json!(self.generation);
        record["attestation_command_id"] = json!(self.proof.command);
        record["attestor_fingerprint"] = json!(
            PublicKey::from_sec1(&binding.key)
                .map_err(Error::from)?
                .fingerprint()
        );

        Ok(record)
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
    binding_scope: String,
    proof_level: String,
}

#[derive(sqlx::FromRow)]
struct Uploaded {
    version: i64,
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
            || !checklist_domain::source_instructions::is_project_instruction(path)
        {
            return Err(Error::InvalidInput);
        }
        previous = Some(path);
        let _: Digest = sha(&item["sha256"])?;
        if item["link_chain"].is_null() {
            exact_fields(item, &["path", "sha256"])?;
        } else {
            validate_chain(item, path)?;
        }
        let mut item = item.clone();
        item["source_capture_id"] = json!(object);
        item["source_sha256"] = json!(source_sha);
        result.push(item);
    }
    Ok(json!(result))
}

fn check_capture_fields(capture: &Value) -> Result<(), Error> {
    const BASE: [&str; 8] = ["bytes", "archive_sha256", "sha256", "base_revision", "index_sha256", "git_path", "git_version", "instruction_refs"];
    const SCOPED: [&str; 9] = ["bytes", "archive_sha256", "sha256", "base_revision", "index_sha256", "git_path", "git_version", "instruction_refs", "relevance"];
    let Some(rel) = capture.get("relevance") else { return exact_fields(capture, &BASE); };
    exact_fields(capture, &SCOPED)?;
    let parsed: SourceRelevance = serde_json::from_value(rel.clone()).map_err(|_| Error::InvalidInput)?;
    parsed.validate().then_some(()).ok_or(Error::InvalidInput)
}

fn validate_capture(capture: &Value) -> Result<(), Error> {
    check_capture_fields(capture)?;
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
    Ok(())
}

fn validate_chain(item: &Value, path: &str) -> Result<(), Error> {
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
    Ok(())
}
