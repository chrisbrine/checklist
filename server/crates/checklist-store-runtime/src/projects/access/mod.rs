//! Runtime composition for project access and production operation dispatch.

use crate::{
    Error,
    admission::{Caller, Receipt, ReceiptBody, Scope, Terminal},
    base::Lane,
    identity::{AgentAction, AuthError, IdentityService, Mutation, Subject},
    projects::{self, Actor, Read, ReadError, ResourceView},
    queues::Lease,
};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_project_access::ProjectAccess;
use serde_json::Value;
use uuid::Uuid;

mod bound;

impl IdentityService {
    pub fn project_access(&self) -> ProjectAccess<'_> {
        ProjectAccess {
            primary: &self.store.primary,
            identity: self,
            origin: self.t3_origin(),
            key_version: self.key_version,
            hooks: &projects::Hooks,
        }
    }

    pub async fn read_project_resource(
        &self,
        access: &str,
        read: Read<'_>,
        args: &Value,
    ) -> Result<ResourceView, ReadError> {
        self.project_access()
            .read_project_resource(access, read, args)
            .await
    }

    pub async fn read_project_resource_conditional(
        &self,
        access: &str,
        read: Read<'_>,
        args: &Value,
        if_none_match: Option<&str>,
    ) -> Result<ResourceView, ReadError> {
        self.project_access()
            .read_project_resource_conditional(access, read, args, if_none_match)
            .await
    }

    pub fn write_project_resource<'a>(
        &'a self,
        access: &'a str,
        method: &'static str,
        project: Option<&'a str>,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, AuthError>> {
        Box::pin(async move {
            self.project_access()
                .write_project_resource(access, method, project, args, mutation)
                .await
        })
    }

    pub async fn project_operation(&self, access: &str, id: Uuid) -> Result<Receipt, AuthError> {
        self.project_access().project_operation(access, id).await
    }
}

fn action(method: &'static str, permission: Permission) -> AgentAction {
    AgentAction {
        method,
        role: "worker",
        capability: method,
        permission,
    }
}
