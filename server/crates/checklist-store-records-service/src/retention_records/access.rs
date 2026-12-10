use super as records;
use checklist_domain::{
    identity::{Audience, Permission},
    retention_records::Method,
};
use checklist_store_admission::{
    AdmissionStore, Authorize, Caller, CommandId, IssuerKind, OperationRun, Receipt, RemovalScope,
    Scope, authority::check_caller, queues::Lease,
};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_identity_access::{
    AgentAction, AgentCommand, AuthError, IdentityService, Mutation, OwnerCommand, Subject,
};
use checklist_store_retention::retention_records::{
    queued::{Ingress, Work},
    validate,
};
use records::grant_generation;
use serde_json::Value;
use sqlx::PgConnection;
use std::sync::Arc;

#[derive(Clone)]
pub struct Retention {
    primary: Arc<Primary>,
    admission: Arc<AdmissionStore>,
    identity: Arc<IdentityService>,
    cursor_key: [u8; 32],
}

#[derive(Debug)]
pub enum RetentionError {
    Auth(AuthError),
    Store(Error),
    Rule(&'static str, Value),
}

impl From<AuthError> for RetentionError {
    fn from(error: AuthError) -> Self {
        Self::Auth(error)
    }
}

impl From<Error> for RetentionError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

impl From<checklist_store_retention::Fault> for RetentionError {
    fn from(error: checklist_store_retention::Fault) -> Self {
        match error {
            checklist_store_retention::Fault::Rule(code, details) => Self::Rule(code, details),
            checklist_store_retention::Fault::Store(error) => Self::Store(error),
        }
    }
}

impl RetentionError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Auth(error) => error.code(),
            Self::Store(error) => error.code(),
            Self::Rule(code, _) => code,
        }
    }

    pub fn details(&self) -> Value {
        match self {
            Self::Rule(_, details) => details.clone(),
            _ => serde_json::json!({}),
        }
    }
}

impl Retention {
    pub fn new(
        primary: Arc<Primary>,
        admission: Arc<AdmissionStore>,
        identity: Arc<IdentityService>,
        verifier: &[u8; 32],
    ) -> Self {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, verifier);
        let tag = ring::hmac::sign(&key, b"checklist:retention-receipts:v1");
        let mut cursor_key = [0; 32];
        cursor_key.copy_from_slice(tag.as_ref());
        Self {
            primary,
            admission,
            identity,
            cursor_key,
        }
    }

    pub async fn submit<'a>(
        &'a self,
        access: &'a str,
        project: &'a str,
        method: Method,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> Result<Receipt, RetentionError> {
        validate(method, args)?;
        let auth = audience(access, method)?;
        let command_id = mutation.command_id.parse::<CommandId>()?.to_string();
        if auth == Audience::Owner {
            let command = owner_request(project, method, args, mutation);
            return self
                .submit_signed(access, project, method, command, command_id)
                .await;
        }
        if mutation.signature.is_some() {
            return Err(Error::InvalidInput.into());
        }
        let subject = self.identity.authenticate(access, auth).await?;
        let command_id = &command_id;
        let principal = subject.principal().to_owned();
        Ok(self
            .identity
            .submit_agent_boxed(
                access,
                AgentCommand {
                    project,
                    action: action(method),
                    mutation,
                    args,
                },
                (
                    project.to_owned(),
                    args.clone(),
                    command_id.clone(),
                    principal.clone(),
                    method,
                ),
                |db, (project, args, command_id, principal, method)| {
                    Box::pin(async move {
                        Work {
                            ingress: Ingress {
                                project,
                                method: *method,
                                args,
                                command_id,
                            },
                            actor: principal.clone(),
                            proof: None,
                        }
                        .admit(db)
                        .await
                    })
                },
            )
            .await?)
    }

    async fn submit_signed(
        &self,
        access: &str,
        project: &str,
        method: Method,
        command: OwnerCommand<'_>,
        command_id: String,
    ) -> Result<Receipt, RetentionError> {
        let owned_project = project.to_owned();
        let owned_args = command.args.clone();
        Ok(self
            .identity
            .submit_owner(access, command, move |db, proof| {
                let project = owned_project.clone();
                let args = owned_args.clone();
                let command_id = command_id.clone();
                Box::pin(async move {
                    Work {
                        ingress: Ingress {
                            project: &project,
                            method,
                            args: &args,
                            command_id: &command_id,
                        },
                        actor: proof.principal().into(),
                        proof: Some(proof.proof_id()),
                    }
                    .admit(db)
                    .await
                })
            })
            .await?)
    }

    pub async fn read(
        &self,
        access: &str,
        project: &str,
        method: Method,
        args: &Value,
    ) -> Result<Value, RetentionError> {
        validate(method, args)?;
        if !method.read() {
            return Err(Error::InvalidInput.into());
        }
        let auth = audience(access, method)?;
        let subject = self.identity.authenticate(access, auth).await?;
        let snapshot = checklist_store_identity::CredentialIdentity {
            audience: subject.audience(),
            id: subject.issuer_id().into(),
            principal: subject.principal().into(),
            generation: subject.generation(),
            epoch: subject.authority_epoch(),
        };
        let context = records::ReadContext {
            identity: self.primary.identity(),
            subject: &snapshot,
            cursor_key: &self.cursor_key,
            project,
            method,
            args,
        };
        if auth == Audience::Agent {
            let read = async |db: &mut PgConnection| {
                Ok::<_, Error>(records::read(db, &context).await.map_err(RetentionError::from))
            };
            return self
                .identity
                .with_agent_authority(access, project, action(method), read)
                .await?;
        }
        let (mut db, current) = self.primary.begin(Lane::Snapshot).await?;
        let who = caller(&subject);
        let generation = grant_generation(&mut db, project, subject.issuer_id()).await?;
        check_caller(
            &mut db,
            current.authority_epoch,
            who,
            Scope::Project {
                id: project,
                grant_generation: generation,
            },
        )
        .await?;
        let result = records::read(&mut db, &context).await?;
        db.commit().await.map_err(Error::from)?;
        Ok(result)
    }

    /// The operation runner supplies the already-started run and its original
    /// caller/scope. Common admission owns the lease and publication fences.
    pub async fn finish_queued(
        &self,
        method: Method,
        actor: (Caller<'_>, Scope<'_>),
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<(), Error> {
        records::Queued {
            admission: &self.admission,
            identity: self.primary.identity(),
        }
        .finish_queued(method, actor, run, lease, policy)
        .await
    }
}

fn audience(access: &str, method: Method) -> Result<Audience, RetentionError> {
    if access.starts_with("owner.access.") {
        Ok(Audience::Owner)
    } else if access.starts_with("agent.access.") && !method.owner_only() {
        Ok(Audience::Agent)
    } else if access.starts_with("agent.access.") {
        Err(Error::Unauthorized.into())
    } else {
        Err(AuthError::Unauthenticated.into())
    }
}

fn action(method: Method) -> AgentAction {
    AgentAction {
        method: method.name(),
        capability: method.name(),
        role: "worker",
        permission: if method.read() {
            Permission::Read
        } else {
            Permission::Write
        },
    }
}

fn caller(subject: &Subject) -> Caller<'_> {
    Caller::Issuer {
        principal: subject.principal(),
        id: subject.issuer_id(),
        kind: IssuerKind::OwnerDevice,
        generation: subject.generation(),
        authority_epoch: subject.authority_epoch(),
    }
}

fn owner_request<'a>(
    project: &'a str,
    method: Method,
    args: &'a Value,
    mutation: Mutation<'a>,
) -> OwnerCommand<'a> {
    OwnerCommand {
        method: method.name(),
        project: Some(project),
        command_id: mutation.command_id,
        admission: mutation.admission,
        signature: mutation.signature,
        args,
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: method == Method::Purge,
    }
}
