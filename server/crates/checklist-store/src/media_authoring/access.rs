//! Connect the media fragment to the same verified owner and broker admission as other writes.

use super::{
    AgentAction, AuthError, IdentityService, Mutation, OwnerCommand, Subject,
    owner::{check_agent_project, project_generation},
};
use crate::{
    Error,
    admission::{
        CommandOutcome, Operation, OperationState, Receipt, ReceiptBody, ReceiptOutcome,
        RemovalScope, Scope, Terminal, TransactionWork,
    },
    base::Lane,
    media_authoring::{self as media, Admission, Fault, Method, records::body_for_storage},
    projects::{Actor, ResourceView, resource_etag},
};
use checklist_domain::identity::{Audience, Permission};
use serde_json::{Value, json};
use sqlx::PgConnection;

fn audience(access: &str, method: Method) -> Result<Audience, Fault> {
    if access.starts_with("owner.access.") {
        return if method.owner() {
            Ok(Audience::Owner)
        } else {
            Err(Fault::rule("FORBIDDEN"))
        };
    }
    if access.starts_with("agent.access.") {
        return if method.worker() {
            Ok(Audience::Agent)
        } else {
            Err(Fault::rule("FORBIDDEN"))
        };
    }
    Err(AuthError::Unauthenticated.into())
}

fn action(method: Method, permission: Permission) -> AgentAction {
    AgentAction {
        method: method.name(),
        capability: method.name(),
        role: "worker",
        permission,
    }
}

impl IdentityService {
    fn media_binding(&self, subject: &Subject, project: &str, grant: i64) -> Admission {
        let key = ring::hmac::sign(&self.key, b"checklist:media-authoring:v1");
        Admission {
            binding: json!({"incarnation":self.store.identity().incarnation,"epoch":subject.epoch,"audience":subject.audience,
                "issuer":subject.id,"principal":subject.principal,"generation":subject.generation,"key_version":self.key_version,
                "project":project,"grant":grant}),
            principal: subject.principal.clone(),
            issuer: subject.id.clone(),
            owner: subject.audience == Audience::Owner,
            proof: None,
            key: ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key.as_ref()),
        }
    }

    pub async fn read_media(
        &self,
        access: &str,
        method: Method,
        project: &str,
        args: &Value,
    ) -> Result<ResourceView, Fault> {
        if !method.read() {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        let audience = audience(access, method)?;
        let (mut db, installation) = self.store.begin(Lane::Snapshot).await?;
        let subject = self
            .check_access(&mut db, access, audience, installation.authority_epoch)
            .await?;
        let grant = project_generation(&mut db, &subject, project).await?;
        if audience == Audience::Agent {
            check_agent_project(
                &mut db,
                &subject,
                Scope::Project {
                    id: project,
                    grant_generation: grant,
                },
                action(method, Permission::Read),
            )
            .await?;
        }
        let auth = self.media_binding(&subject, project, grant);
        let mut pending = None;
        let snapshots = if installation.writable {
            media::lists::SnapshotStorage::Deferred(&mut pending)
        } else {
            media::lists::SnapshotStorage::ReadOnly
        };
        let mut page_access = media::lists::PageAccess {
            auth: &auth,
            snapshots,
        };
        let data = media::reads::read(&mut db, method, project, args, &mut page_access).await?;
        let etag = resource_etag(
            &auth.binding,
            method.name(),
            Some(project),
            args,
            &data,
            Some("media:v1"),
        )?;
        let pending = if let Some(snapshot) = pending {
            let epoch: i64 = sqlx::query_scalar(
                "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1",
            )
            .bind(project)
            .fetch_one(&mut *db)
            .await?;
            Some((snapshot, epoch))
        } else {
            None
        };
        db.commit().await?;
        if let Some((snapshot, observed_removal)) = pending {
            let (mut db, current) = self.store.begin(Lane::Write).await?;
            if current.authority_epoch != installation.authority_epoch {
                return Err(Fault::rule("CURSOR_RESET"));
            }
            // Purge fences this project's snapshot pages before it retires
            // their exact references. The lock also covers the insert below.
            let removal: Option<i64> = sqlx::query_scalar(
                "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE",
            )
            .bind(project)
            .fetch_optional(&mut *db)
            .await?;
            if removal != Some(observed_removal) {
                return Err(Fault::rule("CURSOR_RESET"));
            }
            snapshot.save(&mut db).await?;
            db.commit().await?;
        }
        Ok(ResourceView { data, etag })
    }

    pub async fn write_media(
        &self,
        access: &str,
        method: Method,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, Fault> {
        if method.read() {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        let audience = audience(access, method)?;
        let subject = self.authenticate(access, audience).await?;
        let (mut db, _) = self.store.begin(Lane::Read).await?;
        let grant = project_generation(&mut db, &subject, project).await?;
        db.commit().await?;
        let auth = self.media_binding(&subject, project, grant);
        let command_id = mutation
            .command_id
            .parse::<crate::admission::CommandId>()?
            .to_string();
        let mut receipt = if audience == Audience::Owner {
            let command = OwnerCommand {
                method: method.name(),
                project: Some(project),
                command_id: mutation.command_id,
                admission: mutation.admission,
                signature: mutation.signature,
                args,
                legacy_digest: None,
                removal_scope: RemovalScope::Project,
                removes_content: false,
            };
            let input = Input {
                method,
                project: project.to_owned(),
                args: args.clone(),
                auth,
                command_id,
            };
            self.submit_owner(access, command, move |db, proof| {
                let mut input = input.clone();
                input.auth.proof = Some(proof.proof_id());
                Box::pin(submit(db, input))
            })
            .await?
        } else {
            if mutation.signature.is_some() {
                return Err(Fault::rule("INVALID_INPUT"));
            }
            let input = Input {
                method,
                project: project.to_owned(),
                args: args.clone(),
                auth,
                command_id,
            };
            self.submit_agent(
                access,
                project,
                action(method, Permission::Write),
                mutation.command_id,
                mutation.admission,
                args,
                async move |db| submit(db, input.clone()).await,
            )
            .await?
        };
        // The current grant and the same receipt's scoped payload must remain readable.
        let body = match &mut receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(body))
            | ReceiptOutcome::Operation(Operation {
                state: OperationState::Succeeded(body),
                ..
            }) => body,
            _ => return Ok(receipt),
        };
        if let ReceiptBody::Payload(payload) = *body {
            let (mut db, installation) = self.store.begin(Lane::Snapshot).await?;
            let subject = self
                .check_access(&mut db, access, audience, installation.authority_epoch)
                .await?;
            let grant = project_generation(&mut db, &subject, project).await?;
            if audience == Audience::Agent {
                check_agent_project(
                    &mut db,
                    &subject,
                    Scope::Project {
                        id: project,
                        grant_generation: grant,
                    },
                    action(method, Permission::Write),
                )
                .await?;
            }
            let expected: Option<uuid::Uuid> = sqlx::query_scalar(
                "SELECT payload_id FROM checklist.commands WHERE principal=$1 AND project_id=$2
                 AND method=$3 AND command_id=$4 AND state='succeeded'",
            )
            .bind(subject.principal)
            .bind(project)
            .bind(method.name())
            .bind(&receipt.command_id)
            .fetch_optional(&mut *db)
            .await?
            .flatten();
            if expected != Some(payload) {
                return Err(Error::ResultExpired.into());
            }
            let data = crate::projects::read_receipt_payload(&mut db, payload).await?;
            db.commit().await?;
            *body = ReceiptBody::Inline(data);
        }
        Ok(receipt)
    }

    /// Uses the shared operation runner's captured issuer, grant, and verified proof.
    pub(crate) async fn apply_media_operation(
        &self,
        db: &mut PgConnection,
        method: Method,
        args: &Value,
        scope: Scope<'_>,
        subject: &Subject,
        actor: Actor,
    ) -> Result<TransactionWork<Terminal>, Error> {
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let grant = scope.grant_generation().ok_or(Error::InvalidInput)?;
        let mut auth = self.media_binding(subject, project, grant);
        auth.proof = actor.proof;
        apply(db, method, project, args, &auth, &actor.command_id).await
    }
}

#[derive(Clone)]
struct Input {
    method: Method,
    project: String,
    args: Value,
    auth: Admission,
    command_id: String,
}

async fn submit(
    db: &mut PgConnection,
    mut input: Input,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    if Method::operation(input.method.name()).is_some() {
        let intent = json!({"args":input.args,"owner_proof_id":input.auth.proof});
        let bytes = serde_json::to_vec(&intent).map_err(|_| Error::InvalidInput)?;
        // The fixed operation envelope belongs in the shared inline intent.
        let error = if input.method.validate(&input.args).is_err()
            || bytes.windows(6).any(|part| part == b"\\u0000")
        {
            Some("INVALID_INPUT")
        } else if bytes.len() > 128 * 1024 {
            Some("RESULT_TOO_LARGE")
        } else {
            None
        };
        let outcome = match error {
            Some(code) => CommandOutcome::Complete(Terminal::Failure {
                code: code.into(),
                body: None,
            }),
            None => CommandOutcome::Queue {
                intent: ReceiptBody::Inline(intent),
            },
        };
        return Ok(TransactionWork::new(outcome));
    }
    // Admission rechecks authorization in this same transaction. Bind the token
    // to that grant generation, including a concurrent valid re-enrollment.
    let grant: i64 = sqlx::query_scalar(
        "SELECT generation::bigint FROM checklist.project_grants
         WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL FOR SHARE",
    )
    .bind(&input.project)
    .bind(&input.auth.issuer)
    .fetch_one(&mut *db)
    .await?;
    input.auth.binding["grant"] = json!(grant);
    let work = apply(
        db,
        input.method,
        &input.project,
        &input.args,
        &input.auth,
        &input.command_id,
    )
    .await?;
    Ok(TransactionWork {
        outcome: CommandOutcome::Complete(work.outcome),
        events: work.events,
        wake_jobs: work.wake_jobs,
        protected_refcount: work.protected_refcount,
    })
}

async fn apply(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
    command_id: &str,
) -> Result<TransactionWork<Terminal>, Error> {
    let mut event = None;
    let terminal = match media::execute(db, method, project, args, auth).await {
        Ok(data) => {
            let family = if method.name().starts_with("media_type_") {
                media::TYPE
            } else if method.name().starts_with("media_item_") {
                media::ITEM
            } else {
                media::ROUND
            };
            if let (Some(id), Some(revision)) = (data["id"].as_str(), data["revision"].as_i64()) {
                let actor = Actor {
                    principal: auth.principal.clone(),
                    issuer: auth.issuer.clone(),
                    generation: auth.binding["generation"].as_i64().ok_or(Error::Conflict)?,
                    key_version: i32::try_from(
                        auth.binding["key_version"]
                            .as_i64()
                            .ok_or(Error::Conflict)?,
                    )
                    .map_err(|_| Error::Conflict)?,
                    proof: auth.proof,
                    command_id: command_id.into(),
                };
                event = Some(actor.event(project, id, family, method.name(), revision, json!({})));
            }
            Terminal::Success(body_for_storage(db, &data).await?)
        }
        Err(Fault::Rule(code, details)) => Terminal::Failure {
            code: code.into(),
            body: Some(ReceiptBody::Inline(details)),
        },
        Err(Fault::Auth(error)) => return Err(error.into()),
    };
    let mut work = TransactionWork::new(terminal);
    work.events.extend(event);
    Ok(work)
}
