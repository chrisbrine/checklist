#[path = "../owner_settings_slice/worker_read.rs"]
mod settings_read;

use super::challenges::{ChallengeSpec, OWNER_COMMAND, consume, envelope_json};
use super::pairing::{ApprovalOwner, current_key, live_issuer, revoke_keys_and_families};
use super::{ApprovedEnrollment, AuthError, Challenge, IdentityService, Subject, now};
use crate::admission::{
    Access, Admission, Authorize, Caller, Command, CommandDigest, CommandId, CommandOutcome,
    Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal, TransactionWork,
};
use crate::base::{Error, Lane, check_identity};
use checklist_domain::identity::{
    Audience, Digest, EnrollmentPurpose, EnrollmentTarget, KeyPurpose, MachineApproval, Permission,
    Signature,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};
use time::Duration;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerHeaders {
    pub device_id: String,
    pub challenge_id: Uuid,
    pub signature: Signature,
}

/// Only the signed owner execution path can construct this handle. The
/// domain stores its ID with owner-origin records in the same transaction.
#[derive(Clone)]
pub struct VerifiedOwner {
    proof_id: Uuid,
    principal: String,
    device: ApprovalOwner,
}

impl VerifiedOwner {
    pub fn proof_id(&self) -> Uuid {
        self.proof_id
    }

    pub fn principal(&self) -> &str {
        &self.principal
    }
}

pub type CommandFuture<'db> =
    Pin<Box<dyn Future<Output = Result<TransactionWork<CommandOutcome>, Error>> + Send + 'db>>;

pub struct OwnerCommand<'a> {
    pub method: &'a str,
    pub project: Option<&'a str>,
    pub command_id: &'a str,
    pub admission: Option<&'a str>,
    pub signature: Option<&'a OwnerHeaders>,
    /// The path-normalized logical arguments from the typed application route.
    pub args: &'a Value,
    pub legacy_digest: Option<&'a str>,
    pub removal_scope: RemovalScope,
    pub removes_content: bool,
}

/// A route-declared operation. The HTTP/MCP method registry supplies these
/// values. Clients never nominate another capability or role for a route.
#[derive(Clone, Copy)]
pub struct AgentAction {
    pub method: &'static str,
    pub capability: &'static str,
    pub role: &'static str,
    pub permission: Permission,
}

#[derive(Clone, Copy)]
enum Authority<'a> {
    Owner {
        attempt: Option<&'a OwnerAttempt<'a>>,
        receipt: Option<CommandId>,
    },
    Agent(Option<AgentAction>),
}

struct Policy<'a> {
    service: &'a IdentityService,
    access: &'a str,
    authority: Authority<'a>,
}

struct OwnerAttempt<'a> {
    method: &'a str,
    project: Option<&'a str>,
    id: CommandId,
    digest: Digest,
    signature: Option<&'a OwnerHeaders>,
}

impl IdentityService {
    pub async fn mint(&self, access: &str, audience: Audience) -> Result<Admission, AuthError> {
        let subject = self.authenticate(access, audience).await?;
        let authority = match audience {
            Audience::Owner => Authority::Owner {
                attempt: None,
                receipt: None,
            },
            Audience::Agent => Authority::Agent(None),
            Audience::Machine => return Err(Error::Unauthorized.into()),
        };
        self.store
            .mint_command(
                subject.caller(),
                &Policy {
                    service: self,
                    access,
                    authority,
                },
            )
            .await
            .map_err(AuthError::from)
    }

    pub async fn owner_challenge(
        &self,
        access: &str,
        method: &str,
        project: Option<&str>,
        command: Uuid,
        digest: Digest,
    ) -> Result<Challenge, AuthError> {
        if command.is_nil()
            || !checklist_domain::identity::identifier_valid(method)
            || method.len() > 256
        {
            return Err(Error::InvalidInput.into());
        }
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
        let subject = self
            .check_access(
                &mut tx,
                access,
                Audience::Owner,
                installation.authority_epoch,
            )
            .await?;
        let grant_generation = match project {
            Some(project) => Some(project_generation(&mut tx, &subject, project).await?),
            None => None,
        };
        current_key(
            &mut tx,
            &subject.id,
            subject.generation,
            KeyPurpose::OwnerSigning,
        )
        .await?;
        let spec = owner_spec(
            &subject,
            method,
            project,
            grant_generation,
            command,
            digest,
            now(&mut tx).await?,
        );
        let challenge = self.new_challenge(&mut tx, spec).await?;
        tx.commit().await?;
        Ok(challenge)
    }

    pub async fn submit_owner<F>(
        &self,
        access: &str,
        command: OwnerCommand<'_>,
        mut apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send,
    {
        validate_args(command.args)?;
        let (subject, scope) = self
            .subject_scope(access, Audience::Owner, command.project)
            .await?;
        let digest = CommandDigest::from_normalized(command.method, command.project, command.args)?;
        let attempt = OwnerAttempt {
            method: command.method,
            project: command.project,
            id: command.command_id.parse()?,
            digest: Digest::from_slice(digest.bytes()).map_err(Error::from)?,
            signature: command.signature,
        };
        let policy = Policy {
            service: self,
            access,
            authority: Authority::Owner {
                attempt: Some(&attempt),
                receipt: None,
            },
        };
        let stored = Command {
            caller: subject.caller(),
            scope,
            method: command.method,
            wire_id: command.command_id,
            proof: command.admission,
            digest,
            legacy_digest: command.legacy_digest,
            removal_scope: command.removal_scope,
            removes_content: command.removes_content,
        };
        let verified = command.signature.map(|headers| VerifiedOwner {
            proof_id: headers.challenge_id,
            principal: subject.principal.clone(),
            device: ApprovalOwner {
                issuer_id: subject.id.clone(),
                generation: subject.generation,
            },
        });
        self.store
            .submit(&stored, &policy, async move |db| {
                let proof = verified.clone().ok_or(Error::Unauthorized)?;
                apply(db, proof).await
            })
            .await
            .map_err(AuthError::from)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn submit_agent<F>(
        &self,
        access: &str,
        project: &str,
        action: AgentAction,
        command_id: &str,
        admission: Option<&str>,
        args: &Value,
        apply: F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(
            &'db mut PgConnection,
        ) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        validate_args(args)?;
        let (subject, scope) = self
            .subject_scope(access, Audience::Agent, Some(project))
            .await?;
        let policy = Policy {
            service: self,
            access,
            authority: Authority::Agent(Some(action)),
        };
        let stored = Command {
            caller: subject.caller(),
            scope,
            method: action.method,
            wire_id: command_id,
            proof: admission,
            digest: CommandDigest::from_normalized(action.method, Some(project), args)?,
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
            removes_content: false,
        };
        self.store.submit(&stored, &policy, apply).await
    }

    pub async fn owner_receipt(
        &self,
        access: &str,
        project: Option<&str>,
        id: &str,
    ) -> Result<Receipt, Error> {
        let (subject, scope) = self.subject_scope(access, Audience::Owner, project).await?;
        let policy = Policy {
            service: self,
            access,
            authority: Authority::Owner {
                attempt: None,
                receipt: Some(id.parse()?),
            },
        };
        self.store
            .command_status(subject.caller(), scope, id, &policy)
            .await
    }

    pub async fn agent_receipt(
        &self,
        access: &str,
        project: &str,
        action: AgentAction,
        id: &str,
    ) -> Result<Receipt, Error> {
        let (subject, scope) = self
            .subject_scope(access, Audience::Agent, Some(project))
            .await?;
        let policy = Policy {
            service: self,
            access,
            authority: Authority::Agent(Some(action)),
        };
        self.store
            .command_status(subject.caller(), scope, id, &policy)
            .await
    }

    pub async fn with_agent_authority<T, F>(
        &self,
        access: &str,
        project: &str,
        action: AgentAction,
        read: F,
    ) -> Result<T, Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    {
        let (mut tx, installation) = self.store.begin(Lane::Snapshot).await?;
        let subject = self
            .check_access(
                &mut tx,
                access,
                Audience::Agent,
                installation.authority_epoch,
            )
            .await?;
        let generation = project_generation(&mut tx, &subject, project).await?;
        check_agent_project(
            &mut tx,
            &subject,
            Scope::Project {
                id: project,
                grant_generation: generation,
            },
            action,
        )
        .await?;
        let result = read(&mut tx).await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn subject_scope<'a>(
        &self,
        access: &str,
        audience: Audience,
        project: Option<&'a str>,
    ) -> Result<(Subject, Scope<'a>), AuthError> {
        let (mut tx, installation) = self.store.begin(Lane::Read).await?;
        let subject = self
            .check_access(&mut tx, access, audience, installation.authority_epoch)
            .await?;
        let scope = match project {
            Some(id) => Scope::Project {
                id,
                grant_generation: project_generation(&mut tx, &subject, id).await?,
            },
            None => Scope::Installation,
        };
        tx.commit().await?;
        Ok((subject, scope))
    }

    async fn admit_owner(
        &self,
        db: &mut PgConnection,
        subject: &Subject,
        attempt: &OwnerAttempt<'_>,
        grant_generation: Option<i64>,
    ) -> Result<(), Error> {
        let id = attempt.id.as_uuid();
        let key = Digest::canonical(&(&subject.principal, id))?;
        let lock = i64::from_be_bytes(key.as_bytes()[..8].try_into().expect("fixed digest"))
            ^ 0x434c_4f57_4e45_5201;
        sqlx::query!("SELECT pg_advisory_xact_lock($1)", lock)
            .execute(&mut *db)
            .await?;

        let reserved = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT FROM checklist.legacy_command_ids WHERE command_id=$1) AS "reserved!""#,
            id,
        ).fetch_one(&mut *db).await?;
        if reserved {
            // 2B checks the exact legacy receipt and never executes it.
            return Ok(());
        }
        let existing = sqlx::query!(
            r#"SELECT digest::bytea AS "digest?", method, project_id::text AS "project_id?"
               FROM checklist.commands WHERE principal=$1 AND command_id=$2"#,
            &subject.principal,
            attempt.id.to_string(),
        )
        .fetch_optional(&mut *db)
        .await?;
        if let Some(existing) = existing {
            self.check_original_device(db, subject, attempt.id).await?;
            if existing.digest.as_deref() != Some(attempt.digest.as_bytes())
                || existing.method.as_deref() != Some(attempt.method)
                || existing.project_id.as_deref() != attempt.project
            {
                return Err(Error::IdempotencyConflict);
            }
            // A terminal or still-queued replay cannot create a new owner proof.
            // Recoverable operations need fresh owner presence to admit more work.
            let recoverable = sqlx::query_scalar!(
                r#"SELECT (state='failed' AND recoverable AND incarnation=$3) AS "recoverable!"
                   FROM checklist.operations WHERE principal=$1 AND command_id=$2 FOR UPDATE"#,
                &subject.principal,
                attempt.id.to_string(),
                self.store.identity().incarnation,
            )
            .fetch_optional(&mut *db)
            .await?;
            if recoverable != Some(true) {
                return Ok(());
            }
            let (envelope, _) = self
                .verify_owner(db, subject, attempt, grant_generation)
                .await?;
            return consume(db, envelope.challenge_id).await;
        }

        let (envelope, key) = self
            .verify_owner(db, subject, attempt, grant_generation)
            .await?;
        consume(db, envelope.challenge_id).await?;
        let headers = attempt.signature.ok_or(Error::Unauthorized)?;
        let fingerprint = key.fingerprint();
        sqlx::query!(
            "INSERT INTO checklist.owner_proofs
             (challenge_id,device_id,device_generation,principal,command_id,action,project_id,
              incarnation,payload_digest,key_fingerprint,signature,signed_envelope,admitted_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,clock_timestamp())",
            envelope.challenge_id,
            &subject.id,
            subject.generation,
            &subject.principal,
            id,
            attempt.method,
            attempt.project,
            envelope.incarnation,
            &attempt.digest.as_bytes()[..],
            &fingerprint.as_bytes()[..],
            &headers.signature.as_bytes()[..],
            envelope_json(&envelope)?,
        )
        .execute(db)
        .await?;
        Ok(())
    }

    async fn verify_owner(
        &self,
        db: &mut PgConnection,
        subject: &Subject,
        attempt: &OwnerAttempt<'_>,
        grant_generation: Option<i64>,
    ) -> Result<
        (
            checklist_domain::identity::Envelope,
            checklist_domain::identity::PublicKey,
        ),
        Error,
    > {
        let headers = attempt.signature.ok_or(Error::Unauthorized)?;
        if headers.device_id != subject.id {
            return Err(Error::Unauthorized);
        }
        let row = self
            .challenge_row(db, headers.challenge_id, subject.epoch, Some(&subject.id))
            .await?;
        let spec = owner_spec(
            subject,
            attempt.method,
            attempt.project,
            grant_generation,
            attempt.id.as_uuid(),
            attempt.digest,
            now(db).await?,
        );
        let envelope =
            self.bound_envelope(&row, headers.challenge_id, &spec, attempt.id.as_uuid())?;
        let key = current_key(
            db,
            &subject.id,
            subject.generation,
            KeyPurpose::OwnerSigning,
        )
        .await?;
        key.verify(&envelope, &headers.signature)
            .map_err(|_| Error::Unauthorized)?;
        Ok((envelope, key))
    }

    async fn check_original_device(
        &self,
        db: &mut PgConnection,
        subject: &Subject,
        id: CommandId,
    ) -> Result<(), Error> {
        let original = sqlx::query_scalar!(
            r#"SELECT device_id::text AS "device!" FROM checklist.owner_proofs
               WHERE principal=$1 AND command_id=$2 AND incarnation=$3
               ORDER BY admitted_at LIMIT 1"#,
            &subject.principal,
            id.as_uuid(),
            self.store.identity().incarnation,
        )
        .fetch_optional(db)
        .await?;
        if original.as_ref().is_some_and(|id| id != &subject.id) {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }

    pub async fn approve_enrollment(
        self: &Arc<Self>,
        access: &str,
        signed: Mutation<'_>,
        target: EnrollmentTarget,
        machine: Option<MachineApproval>,
        purpose: EnrollmentPurpose,
    ) -> Result<(Receipt, Option<ApprovedEnrollment>), AuthError> {
        let method = match purpose {
            EnrollmentPurpose::AdditionalOwner => "POST /v1/auth/owner/enrollments",
            EnrollmentPurpose::MachineEnroll => "POST /v1/auth/machines/enrollments",
            EnrollmentPurpose::MachineKeyRotation | EnrollmentPurpose::OwnerKeyRotation => {
                "POST /v1/auth/issuers/{id}/key-approvals"
            }
            EnrollmentPurpose::FirstOwner => return Err(Error::Unauthorized.into()),
        };
        let args = json!({"purpose":purpose,"target":target,"machine":machine});
        let issued = Arc::new(Mutex::new(None));
        let service = self.clone();
        let pending = issued.clone();
        let receipt = self
            .submit_owner(
                access,
                signed.owner_command(method, &args),
                move |db, owner| {
                    let service = service.clone();
                    let pending = pending.clone();
                    let target = target.clone();
                    let machine = machine.clone();
                    Box::pin(async move {
                        let epoch = check_identity(db, service.store.identity(), Some(Lane::Write))
                            .await?
                            .authority_epoch;
                        let approved = service
                            .create_approval(
                                db,
                                epoch,
                                purpose,
                                target,
                                machine,
                                Some(owner.device),
                            )
                            .await?;
                        let id = approved.approval_id;
                        *pending.lock().map_err(|_| Error::Conflict)? = Some(approved);
                        Ok(success(json!({"approval_id": id})))
                    })
                },
            )
            .await?;
        let mut issued = issued.lock().map_err(|_| Error::Conflict)?.take();
        // A cancelled transaction attempt can have generated an unused code.
        // Publish a code only when its exact non-secret locator committed.
        if let Some(approved) = &issued
            && !matches!(&receipt.outcome, ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data)))
                if data.get("approval_id") == Some(&json!(&approved.approval_id)))
        {
            issued = None;
        }
        Ok((receipt, issued))
    }

    pub async fn revoke_issuer(
        &self,
        access: &str,
        signed: Mutation<'_>,
        issuer: &str,
    ) -> Result<Receipt, AuthError> {
        let args = json!({"issuer_id": issuer});
        let issuer = issuer.to_owned();
        self.submit_owner(access, signed.owner_command("POST /v1/auth/issuers/{id}/revoke", &args), move |db, _| {
            let issuer = issuer.clone();
            Box::pin(async move {
            let target = live_issuer(db, &issuer, true).await?;
            let changed = sqlx::query!(
                "UPDATE checklist.issuer_bindings SET generation=generation+1,revoked_at=clock_timestamp()
                 WHERE id=$1 AND generation=$2 AND revoked_at IS NULL",
                &issuer, target.generation,
            ).execute(&mut *db).await?.rows_affected();
            if changed != 1 {
                return Err(Error::Unauthorized);
            }
            revoke_keys_and_families(db, &issuer).await?;
            if target.kind == Audience::Agent.issuer_kind() {
                sqlx::query!(
                    "UPDATE checklist.sessions
                     SET authorization_generation=authorization_generation+1,revision=revision+1,state='fenced'
                     WHERE id=$1",
                    &issuer,
                ).execute(&mut *db).await?;
                sqlx::query!(
                    "UPDATE checklist.triage_orchestrations
                     SET state='fenced',ended_at=clock_timestamp(),revision=revision+1
                     WHERE session_id=$1 AND ended_at IS NULL",
                    &issuer,
                ).execute(&mut *db).await?;
            }
            Ok(success(json!({"issuer_id": issuer})))
            })
        }).await
    }

    pub async fn revoke_grant(
        &self,
        access: &str,
        signed: Mutation<'_>,
        project: &str,
        issuer: &str,
    ) -> Result<Receipt, AuthError> {
        let args = json!({"project_id": project, "issuer_id": issuer});
        let mut command = signed.owner_command(
            "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
            &args,
        );
        command.project = Some(project);
        let project = project.to_owned();
        let issuer = issuer.to_owned();
        self.submit_owner(access, command, move |db, _| {
            let issuer = issuer.clone();
            let project = project.clone();
            Box::pin(async move {
            let changed = sqlx::query!(
                "UPDATE checklist.project_grants SET generation=generation+1,revoked_at=clock_timestamp()
                 WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL",
                &project, &issuer,
            ).execute(db).await?.rows_affected();
            if changed != 1 {
                return Err(Error::Unauthorized);
            }
            Ok(success(json!({"project_id":project,"issuer_id":issuer})))
            })
        }).await
    }
}

pub struct Mutation<'a> {
    pub command_id: &'a str,
    pub admission: Option<&'a str>,
    pub signature: Option<&'a OwnerHeaders>,
}

impl<'a> Mutation<'a> {
    fn owner_command(&self, method: &'a str, args: &'a Value) -> OwnerCommand<'a> {
        OwnerCommand {
            method,
            project: None,
            command_id: self.command_id,
            admission: self.admission,
            signature: self.signature,
            args,
            legacy_digest: None,
            removal_scope: RemovalScope::Store,
            removes_content: false,
        }
    }
}

fn success(data: Value) -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(data),
    )))
}

impl Authorize for Policy<'_> {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        let Caller::Issuer {
            id,
            principal,
            generation,
            authority_epoch,
            ..
        } = caller
        else {
            return Err(Error::Unauthorized);
        };
        let audience = match self.authority {
            Authority::Owner { .. } => Audience::Owner,
            Authority::Agent(_) => Audience::Agent,
        };
        let subject = self
            .service
            .check_access(db, self.access, audience, authority_epoch)
            .await?;
        if subject.id != id || subject.principal != principal || subject.generation != generation {
            return Err(Error::Unauthorized);
        }
        match (self.authority, access) {
            (_, Access::Mint) if scope == Scope::Installation => Ok(()),
            (
                Authority::Owner {
                    attempt: Some(attempt),
                    ..
                },
                Access::Command { method },
            ) if attempt.method == method && attempt.project == scope.project() => {
                self.service
                    .admit_owner(db, &subject, attempt, scope.grant_generation())
                    .await
            }
            (
                Authority::Owner {
                    receipt: Some(id), ..
                },
                Access::Receipt { .. },
            ) => self.service.check_original_device(db, &subject, id).await,
            (
                Authority::Agent(Some(action)),
                Access::Command { method } | Access::Receipt { method },
            ) if action.method == method => check_agent_project(db, &subject, scope, action).await,
            _ => Err(Error::Unauthorized),
        }
    }
}

fn validate_args(args: &Value) -> Result<(), Error> {
    let args = args.as_object().ok_or(Error::InvalidInput)?;
    if [
        "actor",
        "role",
        "origin",
        "human_origin",
        "owner_proof",
        "proof_id",
        "device_id",
    ]
    .iter()
    .any(|field| args.contains_key(*field))
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn owner_spec<'a>(
    subject: &'a Subject,
    method: &'a str,
    project: Option<&'a str>,
    grant_generation: Option<i64>,
    id: Uuid,
    digest: Digest,
    now: time::OffsetDateTime,
) -> ChallengeSpec<'a> {
    ChallengeSpec {
        epoch: subject.epoch,
        issuer_id: &subject.id,
        issuer_exists: true,
        generation: subject.generation,
        purpose: OWNER_COMMAND,
        method,
        project,
        grant_generation,
        command_id: Some(id),
        digest,
        enrollment: None,
        expires: now + Duration::seconds(120),
    }
}

pub(super) async fn project_generation(
    db: &mut PgConnection,
    subject: &Subject,
    project: &str,
) -> Result<i64, Error> {
    sqlx::query_scalar!(
        r#"SELECT generation::bigint AS "generation!" FROM checklist.project_grants
           WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL FOR SHARE"#,
        project,
        &subject.id,
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)
}

pub(super) async fn check_agent_project(
    db: &mut PgConnection,
    subject: &Subject,
    scope: Scope<'_>,
    action: AgentAction,
) -> Result<(), Error> {
    let Scope::Project {
        id,
        grant_generation,
    } = scope
    else {
        return Err(Error::Unauthorized);
    };
    let binding =
        super::broker::verify_broker_session(db, &subject.id, subject.generation, None).await?;
    if !binding.roles.contains(action.role) || !binding.capabilities.contains(action.capability) {
        return Err(Error::Unauthorized);
    }
    let permission = sqlx::query_scalar!(
        "SELECT w.permission
         FROM checklist.project_grants g
         JOIN checklist.workspace_grants w ON w.id=g.workspace_id AND w.project_id=g.project_id
         JOIN checklist.identity_workspace_capabilities a ON a.workspace_id=w.id
         JOIN checklist.project_grants m ON m.project_id=w.project_id AND m.issuer_id=w.machine_id
         WHERE g.project_id=$1 AND g.issuer_id=$2 AND g.generation=$3 AND g.workspace_id=$4
           AND g.revoked_at IS NULL AND w.revoked_at IS NULL AND m.revoked_at IS NULL
           AND g.capabilities ? $5::text AND a.capabilities ? $5::text AND m.capabilities ? $5::text
         FOR SHARE OF g,w,a,m",
        id,
        &subject.id,
        grant_generation,
        &binding.workspace_id,
        action.capability,
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    if !super::broker::workspace_permits(&permission, action.permission) {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

#[path = "../projects/access.rs"]
mod projects_access;

