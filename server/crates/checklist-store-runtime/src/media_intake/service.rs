use super::{MediaObjects, OriginalRead};
use crate::media_authoring::{self as media, Admission, Fault};
use crate::{
    Error, Store,
    admission::{
        Caller, CommandId, CommandOutcome, IssuerKind, Receipt, ReceiptBody, ReceiptOutcome,
        RemovalScope, Scope, Terminal, TransactionWork,
    },
    base::Lane,
    identity::{
        AgentAction, AgentCommand, AuthError, IdentityService, Mutation, OwnerCommand, Subject,
    },
    projects::ResourceView,
};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_media_intake as engine;
use engine::Method;
use ring::hmac;
use serde_json::Value;
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
pub struct MediaIntake {
    identity: Arc<IdentityService>,
    store: Arc<Store>,
    authoring_key: hmac::Key,
    cursor_key: ring::aead::LessSafeKey,
    key_version: i32,
    objects: Option<Arc<MediaObjects>>,
    #[cfg(feature = "media-intake-test-support")]
    test_verifier: Option<Arc<dyn engine::FileVerifier>>,
}

use checklist_store_media_service::media_intake::{
    self as execution, ExecutionContext, Work, scope,
};
pub use checklist_store_media_service::media_intake::{OperationInput, PreparedSelection};

impl MediaIntake {
    /// Both media fragments use the primary's identity verifier and key version.
    /// Without a configured 4A service, only literal intake is available.
    pub fn new(
        identity: Arc<IdentityService>,
        store: Arc<Store>,
        verifier: &[u8; 32],
        key_version: i32,
        objects: Option<Arc<MediaObjects>>,
    ) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, verifier);
        let authoring_key = hmac::sign(&key, b"checklist:media-authoring:v1");
        let cursor_key = hmac::sign(&key, b"checklist:media-intake-cursor:v1");
        Self {
            identity,
            store,
            authoring_key: hmac::Key::new(hmac::HMAC_SHA256, authoring_key.as_ref()),
            cursor_key: ring::aead::LessSafeKey::new(
                ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, cursor_key.as_ref())
                    .expect("SHA-256 key"),
            ),
            key_version,
            objects,
            #[cfg(feature = "media-intake-test-support")]
            test_verifier: None,
        }
    }

    #[cfg(feature = "media-intake-test-support")]
    pub fn with_test_file_verifier(mut self, verifier: Arc<dyn engine::FileVerifier>) -> Self {
        self.test_verifier = Some(verifier);
        self
    }

    pub async fn original_read(&self, access: &str, input: &OriginalRead) -> Result<Value, Fault> {
        let request: engine::ValidatedOriginalRead<'_> = engine::validate_original_read(input)?;
        let subject = self.identity.authenticate(access, Audience::Owner).await?;
        let (mut db, _) = self.store.begin(Lane::Write).await?;
        let project = &input.project_id;
        let caller = caller(&subject);
        let grant = scope(&mut db, caller, project).await?;
        // Recheck the access credential while the live issuer and grant are locked.
        self.identity.authenticate(access, Audience::Owner).await?;
        let auth = self.binding(caller, grant, None)?;
        let objects = self
            .objects
            .as_ref()
            .ok_or_else(|| Fault::rule("OBJECT_STORE_UNAVAILABLE"))?;
        let data = engine::original_read(&mut db, &auth, request, &objects.inner).await?;
        db.commit().await?;
        Ok(data)
    }

    /// Run after start_operation and outside the terminal transaction. The runner
    /// must still commit through finish_operation, which owns the original epoch.
    pub async fn prepare_selected(
        &self,
        input: &OperationInput<'_>,
    ) -> Result<Option<PreparedSelection>, Fault> {
        execution::prepare_selected(execution::PrepareInput {
            context: self.execution_context(),
            input,
            objects: self.objects.as_ref().map(|objects| &objects.inner),
            #[cfg(feature = "media-intake-test-support")]
            test_verifier: self.test_verifier.as_deref(),
        })
        .await
    }
    fn binding(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        proof: Option<Uuid>,
    ) -> Result<Admission, Error> {
        media::binding(
            caller,
            scope,
            proof,
            self.store.identity().incarnation,
            self.key_version,
            &self.authoring_key,
        )
    }

    pub async fn read<'a>(
        &'a self,
        access: &'a str,
        method: Method,
        project: &'a str,
        args: &'a Value,
    ) -> Result<ResourceView, Fault> {
        if !matches!(method, Method::Get | Method::PublicationPreview) {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        engine::validate(method, args)?;
        let audience = audience(access, method)?;
        let subject = self.identity.authenticate(access, audience).await?;
        if audience == Audience::Agent {
            // Keep the broker and workspace capability locked during the read.
            let result = self
                .identity
                .with_agent_authority(
                    access,
                    project,
                    action(method, Permission::Read),
                    async |db| Ok(self.read_bound(db, &subject, method, project, args).await),
                )
                .await?;
            return result;
        }
        let lane = if method == Method::PublicationPreview && args.get("selection_items").is_some()
        {
            Lane::Write
        } else {
            Lane::Snapshot
        };
        let (mut db, _) = self.store.begin(lane).await?;
        let result = self
            .read_bound(&mut db, &subject, method, project, args)
            .await?;
        db.commit().await?;
        Ok(result)
    }

    async fn read_bound(
        &self,
        db: &mut PgConnection,
        subject: &Subject,
        method: Method,
        project: &str,
        args: &Value,
    ) -> Result<ResourceView, Fault> {
        let caller = caller(subject);
        let scope = scope(db, caller, project).await?;
        let auth = self.binding(caller, scope, None)?;
        engine::read(db, method, project, args, &auth, &self.cursor_key).await
    }

    pub async fn write<'a>(
        &'a self,
        access: &'a str,
        method: Method,
        project: &'a str,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> Result<Receipt, Fault> {
        if matches!(method, Method::Get | Method::PublicationPreview) {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        let audience = audience(access, method)?;
        engine::validate(method, args)?;
        if engine::selected_files(method, args)? {
            engine::validate_sources(&args["sources"])?;
        }
        let subject = self.identity.authenticate(access, audience).await?;
        let work = AdmittedWork {
            service: self.clone(),
            subject,
            method,
            project: project.to_owned(),
            args: args.clone(),
            command_id: mutation.command_id.parse::<CommandId>()?.to_string(),
        };
        let receipt = if audience == Audience::Owner {
            let command = OwnerCommand {
                method: method.name(),
                project: Some(project),
                command_id: mutation.command_id,
                admission: mutation.admission,
                signature: mutation.signature,
                args,
                legacy_digest: None,
                removal_scope: if engine::selected_files(method, args).unwrap_or(false) {
                    RemovalScope::Store
                } else {
                    RemovalScope::Project
                },
                removes_content: false,
            };
            self.identity
                .submit_owner(access, command, move |db, proof| {
                    work.execute(db, Some(proof.proof_id()))
                })
                .await?
        } else {
            if mutation.signature.is_some() {
                return Err(Fault::rule("INVALID_INPUT"));
            }
            self.identity
                .submit_agent(
                    access,
                    AgentCommand {
                        project,
                        action: action(method, Permission::Write),
                        mutation,
                        args,
                    },
                    async move |db| work.execute(db, None).await,
                )
                .await?
        };
        Ok(receipt)
    }

    async fn submit(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        work: Work<'_>,
        proof: Option<Uuid>,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        execution::submit(self.execution_context(), db, caller, work, proof).await
    }
    /// 3I dispatches here inside finish_operation, after rechecking proof, lease and removal epoch.
    pub async fn apply_operation(
        &self,
        db: &mut PgConnection,
        input: OperationInput<'_>,
    ) -> Result<TransactionWork<Terminal>, Error> {
        execution::apply_operation(self.execution_context(), db, input).await
    }
    fn execution_context(&self) -> ExecutionContext<'_> {
        ExecutionContext {
            primary: &self.store.primary,
            key_version: self.key_version,
            authoring_key: &self.authoring_key,
            cursor_key: &self.cursor_key,
        }
    }
    /// The differential harness and 3I can turn a scoped payload receipt into its original reply.
    pub async fn inline_receipt<'a>(
        &'a self,
        access: &'a str,
        method: Method,
        project: &'a str,
        mut receipt: Receipt,
    ) -> Result<Receipt, Fault> {
        use crate::admission::{Operation, OperationState};
        let result = match &mut receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(body))
            | ReceiptOutcome::Operation(Operation {
                state: OperationState::Succeeded(body),
                ..
            }) => body,
            _ => return Ok(receipt),
        };
        let ReceiptBody::Payload(payload) = *result else {
            return Ok(receipt);
        };
        let audience = audience(access, method)?;
        let subject = self.identity.authenticate(access, audience).await?;
        let read = async |db: &mut PgConnection| {
            scope(db, caller(&subject), project).await?;
            let id: Option<Uuid> = sqlx::query_scalar(
                "SELECT payload_id FROM checklist.commands WHERE principal=$1 AND project_id=$2
                 AND method=$3 AND command_id=$4 AND state='succeeded'
                 AND (replay_until > clock_timestamp() OR protected_refcount > 0)",
            )
            .bind(subject.principal())
            .bind(project)
            .bind(method.name())
            .bind(&receipt.command_id)
            .fetch_optional(&mut *db)
            .await?
            .flatten();
            if id != Some(payload) {
                return Err(Error::ResultExpired);
            }
            crate::projects::read_receipt_payload(db, payload).await
        };
        let data = if audience == Audience::Agent {
            self.identity
                .with_agent_authority(access, project, action(method, Permission::Write), read)
                .await?
        } else {
            let (mut db, _) = self.store.begin(Lane::Snapshot).await?;
            let data = read(&mut db).await?;
            db.commit().await?;
            data
        };
        *result = ReceiptBody::Inline(data);
        Ok(receipt)
    }
}

struct AdmittedWork {
    service: MediaIntake,
    subject: Subject,
    method: Method,
    project: String,
    args: Value,
    command_id: String,
}

impl AdmittedWork {
    fn execute<'db>(
        &self,
        db: &'db mut PgConnection,
        proof: Option<Uuid>,
    ) -> crate::identity::CommandFuture<'db> {
        let service = self.service.clone();
        let subject = duplicate(&self.subject);
        let method = self.method;
        let project = self.project.clone();
        let args = self.args.clone();
        let command_id = self.command_id.clone();
        Box::pin(async move {
            service
                .submit(
                    db,
                    caller(&subject),
                    Work {
                        method,
                        project: &project,
                        args: &args,
                        command_id: &command_id,
                    },
                    proof,
                )
                .await
        })
    }
}

fn action(method: Method, permission: Permission) -> AgentAction {
    AgentAction {
        method: method.name(),
        capability: method.name(),
        role: "worker",
        permission,
    }
}

fn audience(access: &str, method: Method) -> Result<Audience, Fault> {
    if access.starts_with("owner.access.") {
        Ok(Audience::Owner)
    } else if access.starts_with("agent.access.") {
        if method.worker() {
            Ok(Audience::Agent)
        } else {
            Err(Fault::rule("FORBIDDEN"))
        }
    } else {
        Err(AuthError::Unauthenticated.into())
    }
}

fn caller(subject: &Subject) -> Caller<'_> {
    Caller::Issuer {
        principal: subject.principal(),
        id: subject.issuer_id(),
        generation: subject.generation(),
        authority_epoch: subject.authority_epoch(),
        kind: if subject.audience() == Audience::Owner {
            IssuerKind::OwnerDevice
        } else {
            IssuerKind::AgentSession
        },
    }
}

fn duplicate(subject: &Subject) -> Subject {
    Subject {
        audience: subject.audience(),
        id: subject.issuer_id().to_owned(),
        principal: subject.principal().to_owned(),
        generation: subject.generation(),
        epoch: subject.authority_epoch(),
    }
}
