mod examples;
mod work;

use super::{MediaObjects, OriginalRead};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_admission::{
    Caller, CommandId, CommandOutcome, Receipt, ReceiptBody, ReceiptOutcome,
    RemovalScope, Scope, Terminal, TransactionWork,
};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_identity_access::{
    AgentCommand, IdentityService, Mutation, OwnerCommand, Subject,
};
use work::{AdmittedWork, action, audience, caller, read_intake_receipt_payload};
use checklist_store_media_authoring::{Admission, Fault};
use checklist_store_media_intake as engine;
use checklist_store_projects::ResourceView;
use engine::Method;
use ring::hmac;
use serde_json::Value;
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
pub struct MediaIntake {
    identity: Arc<IdentityService>,
    primary: Arc<Primary>,
    authoring_key: hmac::Key,
    cursor_key: ring::aead::LessSafeKey,
    key_version: i32,
    objects: Option<Arc<MediaObjects>>,
    #[cfg(feature = "media-intake-test-support")]
    test_verifier: Option<Arc<dyn engine::FileVerifier>>,
}

use super::{self as execution, ExecutionContext, Work, scope};
use super::{OperationInput, PreparedSelection};
use crate::media_authoring as media;

impl MediaIntake {
    /// Both media fragments use the primary's identity verifier and key version.
    /// Without a configured 4A service, only literal intake is available.
    pub fn new(
        identity: Arc<IdentityService>,
        primary: Arc<Primary>,
        verifier: &[u8; 32],
        key_version: i32,
        objects: Option<Arc<MediaObjects>>,
    ) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, verifier);
        let authoring_key = hmac::sign(&key, b"checklist:media-authoring:v1");
        let cursor_key = hmac::sign(&key, b"checklist:media-intake-cursor:v1");
        Self {
            identity,
            primary,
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
        let (mut db, _) = self.primary.begin(Lane::Write).await?;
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
            self.primary.identity().incarnation,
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
        let (mut db, _) = self.primary.begin(lane).await?;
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
            self.submit_owner_intake(access, (project, method, args), mutation, work)
                .await?
        } else {
            self.submit_agent_intake(access, (project, method, args), mutation, work)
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
            primary: &self.primary,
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
        use checklist_store_admission::{Operation, OperationState};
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
            read_intake_receipt_payload(db, &subject, project, method, &receipt.command_id, payload)
                .await
        };
        let data = if audience == Audience::Agent {
            self.identity
                .with_agent_authority(access, project, action(method, Permission::Write), read)
                .await?
        } else {
            let (mut db, _) = self.primary.begin(Lane::Snapshot).await?;
            let data = read(&mut db).await?;
            db.commit().await?;
            data
        };
        *result = ReceiptBody::Inline(data);
        Ok(receipt)
    }

    async fn submit_owner_intake(
        &self,
        access: &str,
        (project, method, args): (&str, Method, &Value),
        mutation: Mutation<'_>,
        work: AdmittedWork,
    ) -> Result<Receipt, Fault> {
        let removal_scope = if engine::selected_files(method, args).unwrap_or(false) {
            RemovalScope::Store
        } else {
            RemovalScope::Project
        };
        let command = OwnerCommand {
            method: method.name(),
            project: Some(project),
            command_id: mutation.command_id,
            admission: mutation.admission,
            signature: mutation.signature,
            args,
            legacy_digest: None,
            removal_scope,
            removes_content: false,
        };
        Ok(self
            .identity
            .submit_owner(access, command, move |db, proof| {
                work.execute(db, Some(proof.proof_id()))
            })
            .await?)
    }

    async fn submit_agent_intake(
        &self,
        access: &str,
        (project, method, args): (&str, Method, &Value),
        mutation: Mutation<'_>,
        work: AdmittedWork,
    ) -> Result<Receipt, Fault> {
        if mutation.signature.is_some() {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        Ok(self
            .identity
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
            .await?)
    }
}
