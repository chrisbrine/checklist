mod work;
use super::{live_scope, scans::ReceiptScans};
use crate::media_authoring as media;
use checklist_domain::identity::{Audience, Permission, identifier_valid};
use checklist_store_admission::{AdmissionStore, Caller, CommandId, Receipt, RemovalScope, Scope, Terminal};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_identity_access::{
    AgentAction, AgentCommand, IdentityService, Mutation, Subject,
};
use checklist_store_media_authoring::Admission;
use checklist_store_media_decisions as engine;
use checklist_store_media_decisions::{Fault, Method};
use checklist_store_project_service::projects::ProjectHooks;
use ring::hmac;
use serde_json::Value;
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;
use work::{Work, receipt_body};

#[derive(Clone)]
pub struct MediaDecisions {
    pub(super) primary: Arc<Primary>,
    pub(super) admission: Arc<AdmissionStore>,
    pub(super) hooks: &'static dyn ProjectHooks,
    identity: Arc<IdentityService>,
    pub(super) key: hmac::Key,
    cursor_key: ring::aead::LessSafeKey,
    pub(super) key_version: i32,
    pub(super) scans: Arc<ReceiptScans>,
}

impl MediaDecisions {
    pub fn new(
        primary: Arc<Primary>,
        admission: Arc<AdmissionStore>,
        hooks: &'static dyn ProjectHooks,
        identity: Arc<IdentityService>,
        verifier: &[u8; 32],
        key_version: i32,
    ) -> Self {
        let root = hmac::Key::new(hmac::HMAC_SHA256, verifier);
        let key = hmac::sign(&root, b"checklist:media-authoring:v1");
        let cursor_key = hmac::sign(&root, b"checklist:media-decision-cursor:v1");
        Self {
            primary,
            admission,
            hooks,
            identity,
            key: hmac::Key::new(hmac::HMAC_SHA256, key.as_ref()),
            cursor_key: ring::aead::LessSafeKey::new(
                ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, cursor_key.as_ref())
                    .expect("SHA-256"),
            ),
            key_version,
            scans: Arc::default(),
        }
    }

    pub fn write<'a>(
        &'a self, access: &'a str, method: Method, project: &'a str, args: &'a Value, mutation: Mutation<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Receipt, Fault>> + Send + 'a>> {
        Box::pin(self.write_inner(access, method, project, args, mutation))
    }
    async fn write_inner(&self, access: &str, method: Method, project: &str, args: &Value, mutation: Mutation<'_>) -> Result<Receipt, Fault> {
        if method.read() || !identifier_valid(project) {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        crate::required::decision(method, args)?;
        let audience = audience(access, method)?;
        let subject = self.identity.authenticate(access, audience).await?;
        let command_id = mutation.command_id.parse::<CommandId>()?.to_string();
        let principal = subject.principal().to_owned();
        let work = Work { service: self.clone(), method, subject: Arc::new(subject), project: project.into(), args: args.clone(), command_id };
        let result = self.submit_write(access, audience, args, mutation, work).await?;
        self.check_deletion_receipt(&principal, &result.command_id).await?;
        Ok(result)
    }

    async fn submit_write(&self, access: &str, audience: Audience, args: &Value, mutation: Mutation<'_>, work: Work) -> Result<Receipt, Fault> {
        let (method, project) = (work.method, work.project.clone());
        if audience == Audience::Owner {
            return self
                .submit_owner_write(access, (method, &project, args), mutation, work)
                .await;
        }
        if mutation.signature.is_some() {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        let cmd = AgentCommand { project: &project, action: action(method), mutation, args };
        Ok(self.identity.submit_agent(access, cmd, async move |db| work.clone().run(db, None).await).await?)
    }

    async fn submit_owner_write(
        &self,
        access: &str,
        (method, project, args): (Method, &str, &Value),
        mutation: Mutation<'_>,
        work: Work,
    ) -> Result<Receipt, Fault> {
        let mut command = mutation.owner_command(method.name(), args);
        command.project = Some(project);
        command.removal_scope = RemovalScope::Project;
        command.removes_content = method == Method::RoundDelete;
        Ok(self
            .identity
            .submit_owner(access, command, move |db, proof| work.clone().run(db, Some(proof)))
            .await?)
    }

    async fn check_deletion_receipt(&self, principal: &str, command: &str) -> Result<(), Error> {
        let (mut db, _) = self.primary.begin(Lane::Read).await?;
        let result = engine::check_deletion_projection(&mut db, principal, command).await;
        db.commit().await?;
        result
    }

    /// Project the wait only after the caller has read the exact operation.
    pub async fn deletion_waiting_reason(
        &self,
        project: &str,
        operation: Uuid,
    ) -> Result<Option<&'static str>, Error> {
        let (mut db, _) = self.primary.begin(Lane::Read).await?;
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.storage_jobs j JOIN checklist.operations o ON o.id=$2
             WHERE j.project_id=$1 AND j.cause='media_round_delete' AND j.state IN ('preparing','deleting')
               AND (j.summary->>'operation')=o.id::text AND j.summary->>'phase'='recovery'
               AND o.project_id=j.project_id AND o.state='running')",
        ).bind(project).bind(operation).fetch_one(&mut *db).await?;
        db.commit().await?;
        Ok(waiting.then_some("media_import_recovery"))
    }

    /// Hydrate an already authorized canonical deletion result.
    pub async fn deletion_result(&self, project: &str, result: Value) -> Result<Value, Fault> {
        let (mut db, _) = self.primary.begin(Lane::Snapshot).await?;
        let data = engine::project_deletion_result(&mut db, project, result).await?;
        db.commit().await?;
        Ok(data)
    }

    pub fn read<'a>(
        &'a self, access: &'a str, method: Method, project: &'a str, args: &'a Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, Fault>> + Send + 'a>> {
        Box::pin(self.read_inner(access, method, project, args))
    }
    async fn read_inner(&self, access: &str, method: Method, project: &str, args: &Value) -> Result<Value, Fault> {
        if !method.read() || !identifier_valid(project) {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        method.validate(args).map_err(Fault::rule)?;
        let audience = audience(access, method)?;
        let subject = self.identity.authenticate(access, audience).await?;
        if audience == Audience::Agent {
            return self
                .read_as_agent(access, method, project, args, &subject)
                .await;
        }
        let (mut db, _) = self.primary.begin(Lane::Snapshot).await?;
        let data = self
            .read_bound(&mut db, method, project, args, &subject)
            .await?;
        db.commit().await?;
        Ok(data)
    }

    /// Hydrate only the exact scoped, still-retained command receipt.
    pub async fn receipt_payload(
        &self,
        access: &str,
        method: Method,
        project: &str,
        command: &str,
        payload: Uuid,
    ) -> Result<Value, Fault> {
        let audience = audience(access, method)?;
        let receipt = if audience == Audience::Owner {
            self.identity
                .owner_receipt(access, Some(project), command)
                .await?
        } else {
            self.identity
                .agent_receipt(access, project, action(method), command)
                .await?
        };
        use checklist_store_admission::{OperationState, ReceiptBody, ReceiptOutcome};
        let exact = match receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(id))) => id == payload,
            ReceiptOutcome::Operation(op) => {
                matches!(op.state, OperationState::Succeeded(ReceiptBody::Payload(id)) if id == payload)
            }
            _ => false,
        };
        if !exact {
            return Err(Error::ResultExpired.into());
        }
        let subject = self.identity.authenticate(access, audience).await?;
        self.check_deletion_receipt(subject.principal(), command)
            .await?;
        if audience == Audience::Agent {
            return self
                .read_receipt_as_agent(access, method, project, (command, payload), &subject)
                .await;
        }
        let (mut db, _) = self.primary.begin(Lane::Read).await?;
        let data = receipt_body(&mut db, project, command, payload, &subject).await?;
        db.commit().await?;
        Ok(data)
    }

    async fn read_as_agent(
        &self,
        access: &str,
        method: Method,
        project: &str,
        args: &Value,
        subject: &Subject,
    ) -> Result<Value, Fault> {
        self.identity
            .with_agent_authority(access, project, action(method), async |db| {
                Ok(self.read_bound(db, method, project, args, subject).await)
            })
            .await?
    }

    async fn read_receipt_as_agent(
        &self,
        access: &str,
        method: Method,
        project: &str,
        (command, payload): (&str, Uuid),
        subject: &Subject,
    ) -> Result<Value, Fault> {
        Ok(self
            .identity
            .with_agent_authority(access, project, action(method), async |db| {
                receipt_body(db, project, command, payload, subject).await
            })
            .await?)
    }

    async fn read_bound(
        &self,
        db: &mut PgConnection,
        method: Method,
        project: &str,
        args: &Value,
        subject: &Subject,
    ) -> Result<Value, Fault> {
        let caller = caller(subject);
        let scope = live_scope(db, caller, project).await?;
        let auth = self.binding(caller, scope, None)?;
        let resolved = checklist_store_projects::keys::resolve_args(db, project, args).await?;
        engine::read(db, method, project, &resolved, &auth, &self.cursor_key).await
    }

    pub(super) fn binding(&self, caller: Caller<'_>, scope: Scope<'_>, proof: Option<Uuid>) -> Result<Admission, Error> {
        media::binding(caller, scope, proof, self.primary.identity().incarnation, self.key_version, &self.key)
    }
}

fn caller(subject: &Subject) -> Caller<'_> { subject.caller() }

fn audience(access: &str, method: Method) -> Result<Audience, Fault> {
    crate::media_audience(access, method.owner(), method.worker())
}

fn action(method: Method) -> AgentAction {
    let permission = if method.read() { Permission::Read } else { Permission::Write };
    AgentAction { method: method.name(), capability: method.name(), role: "worker", permission }
}
