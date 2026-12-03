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
        let key = self.credentials.media_authoring_cursor_key();
        Admission {
            binding: json!({"incarnation":self.store.identity().incarnation,"epoch":subject.authority_epoch(),"audience":subject.audience(),
                "issuer":subject.issuer_id(),"principal":subject.principal(),"generation":subject.generation(),"key_version":self.key_version,
                "project":project,"grant":grant}),
            principal: subject.principal().to_owned(),
            issuer: subject.issuer_id().to_owned(),
            owner: subject.audience() == Audience::Owner,
            proof: None,
            key: ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key.as_ref()),
        }
    }
    async fn authorize_media_scope(
        &self,
        db: &mut PgConnection,
        request: &MediaRequest<'_>,
        audience: Audience,
        epoch: i64,
        permission: Permission,
    ) -> Result<(Subject, i64), Fault> {
        let subject = self
            .check_access(db, request.access, audience, epoch)
            .await?;
        let grant = project_generation(db, &subject, request.project).await?;
        if audience == Audience::Agent {
            check_agent_project(
                db,
                &subject,
                Scope::Project {
                    id: request.project,
                    grant_generation: grant,
                },
                action(request.method, permission),
            )
            .await?;
        }
        Ok((subject, grant))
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

struct MediaRequest<'a> {
    access: &'a str,
    method: Method,
    project: &'a str,
    args: &'a Value,
}

#[path = "access/operations.rs"]
mod operations;
#[path = "access/read.rs"]
mod read;
#[path = "access/write.rs"]
mod write;
