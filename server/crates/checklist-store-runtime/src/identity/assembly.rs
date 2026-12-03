//! Snapshot authority shared by the production registry and stream.

mod activity;
mod communication;
mod compatibility;
mod workflow_reads;
pub use activity::ActivityAuthority;
pub use compatibility::CompatibilityRequest;

use super::{
    AgentAction, AuthError, IdentityService, Mutation, OwnerCommand, Subject,
    owner::check_agent_project,
};
use crate::{
    Error, Store,
    activity::{ActivityRequest, AuthorizeActivity, Coverage, CursorKey},
    admission::{Access, Authorize, Caller, Command, CommandDigest, Receipt, RemovalScope, Scope},
    base::Lane,
    projects::{self, Actor, ReadError, ResourceView, resource_etag},
};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_projects::compatibility_policy::preview_policy;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use std::sync::Arc;
use uuid::Uuid;

const WORKSPACE_ROLES: [&str; 3] = ["worker", "reviewer", "orchestrator"];

impl IdentityService {
    pub async fn session_list(
        &self,
        access: &str,
        project: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let task = args.get("task_id").map(projects::id).transpose()?;
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        if subject.audience() == Audience::Owner {
            grants(&mut tx, &subject, Some(project), None).await?;
        } else {
            let live = live_agent_actions(&mut tx, &subject, Some(project)).await?;
            if !live.is_some_and(session_list_permitted) {
                return Err(Error::Unauthorized.into());
            }
        }
        let sessions = checklist_store_identity_service::assembly::session_views::session_rows(
            &mut tx, project, task,
        )
        .await?;
        tx.commit().await?;
        checklist_store_identity_service::assembly::session_views::session_projection(sessions)
    }
    pub async fn policy_preview(
        &self,
        access: &str,
        project: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        grants(
            &mut tx,
            &subject,
            Some(project),
            Some(read_action("policy_preview")),
        )
        .await?;
        let current = projects::project(&mut tx, project).await?;
        let result = preview_policy(&mut tx, project, &current, args).await?;
        tx.commit().await?;
        Ok(result)
    }
}

impl IdentityService {
    /// Choose the exact admission capability from the issuer's own reservation.
    /// The subsequent journal write locks and rechecks that authority.
    pub async fn upload_commit_capability(
        &self,
        project: &str,
        issuer: &str,
        upload: Uuid,
    ) -> Result<&'static str, AuthError> {
        let (mut tx, _) = self.store.begin(Lane::Snapshot).await?;
        let import: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
               JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=u.issuer_id
             WHERE u.id=$1 AND o.project_id=$2 AND u.issuer_id=$3 AND g.revoked_at IS NULL
               AND o.kind='project_import' AND u.capability='import_preview')",
        )
        .bind(upload)
        .bind(project)
        .bind(issuer)
        .fetch_one(&mut *tx)
        .await.map_err(Error::from)?;
        tx.commit().await.map_err(Error::from)?;
        Ok(if import {
            "import_preview"
        } else {
            "attachment_add"
        })
    }
}

pub(super) fn audience(access: &str) -> Result<Audience, AuthError> {
    checklist_store_identity_service::assembly::audience(access)
}
pub(super) async fn grants(
    db: &mut PgConnection,
    subject: &Subject,
    project: Option<&str>,
    action: Option<AgentAction>,
) -> Result<Vec<(String, i64)>, Error> {
    checklist_store_identity_service::assembly::authorization::grants(
        db,
        &super::owner::credential_identity(subject),
        project,
        action,
    )
    .await
}

impl IdentityService {
    pub async fn approval_attachment(
        &self,
        access: &str,
        project: &str,
        request: &str,
        revision: i64,
    ) -> Result<Option<ApprovalAttachment>, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Owner).await?;
        grants(&mut tx, &subject, Some(project), None).await?;
        let candidate: Vec<ApprovalAttachment> = sqlx::query_as(
            "SELECT h.project_id::text AS project,h.task_id::text AS task,a.id::text AS attachment,
                    o.bucket,o.object_key AS key,o.size::bigint,o.sha256::bytea AS digest
             FROM checklist.human_requests h
             JOIN checklist.attachments a ON (a.project_id,a.task_id,a.id)=
                 (h.project_id,h.task_id,h.target_attachment_id)
             JOIN checklist.object_references r ON r.project_id=a.project_id AND r.ticket_id=a.task_id
                 AND r.ref_id=a.id AND r.ref_kind='attachment' AND r.representation='original' AND r.active
             JOIN checklist.objects o ON o.id=r.object_id
             WHERE h.project_id=$1 AND h.id=$2 AND h.revision=$3
               AND a.mode='managed' AND a.availability='available' AND NOT a.unlinked
               AND o.project_id=h.project_id AND o.ticket_id=h.task_id
               AND o.state='available' AND o.bucket_role='managed' AND o.provider_version IS NULL
               AND (a.sha256,a.size)=(o.sha256,o.size) AND h.target_digest=o.sha256
             LIMIT 2",
        )
        .bind(project)
        .bind(request)
        .bind(revision)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let exact: Result<[ApprovalAttachment; 1], _> = candidate.try_into();
        Ok(match exact {
            Ok([candidate]) => Some(candidate),
            Err(_) => None,
        })
    }

    pub(super) async fn scoped_snapshot(
        &self,
        access: &str,
        audience: Audience,
    ) -> Result<(Transaction<'static, Postgres>, Subject), AuthError> {
        let (mut tx, state) = self.store.begin(Lane::Snapshot).await?;
        let subject = self
            .check_access(&mut tx, access, audience, state.authority_epoch)
            .await?;
        Ok((tx, subject))
    }

    pub async fn orchestrator_projection(&self, access: &str) -> Result<ResourceView, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Owner).await?;
        let data: Option<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('revision',h.revision,'designation',
                    CASE WHEN d.id IS NULL THEN NULL ELSE jsonb_build_object(
                        'id',d.id,'session_id',d.session_id,'home_project_id',d.home_project_id,
                        'generation',d.generation,'session_generation',d.session_generation,
                        'label',s.details->>'label',
                        'active',COALESCE(s.state IN ('active','connected') AND s.ended_at IS NULL
                          AND s.authorization_generation=d.session_generation AND i.id IS NOT NULL,false))
                    END)
             FROM checklist.orchestrator_head h LEFT JOIN checklist.orchestrator_designations d
               ON d.id=h.current_designation_id AND d.current
             LEFT JOIN checklist.sessions s ON s.id=d.session_id
             LEFT JOIN checklist.issuer_bindings i ON i.id=s.id AND i.generation=d.session_generation AND i.revoked_at IS NULL",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let data = data.unwrap_or_else(|| json!({"revision":0,"designation":null}));
        let etag = resource_etag(
            &json!([
                self.store.identity().server_id,
                self.store.identity().incarnation,
                subject.authority_epoch(),
                subject.issuer_id(),
                subject.generation()
            ]),
            "checklist_orchestrator_get",
            None,
            &Value::Null,
            &data,
            None,
        )?;
        tx.commit().await?;
        Ok(ResourceView { data, etag })
    }

    /// A catalog projection never replaces authorization at dispatch.
    pub async fn agent_has_action(
        &self,
        access: &str,
        action: AgentAction,
    ) -> Result<bool, AuthError> {
        Ok(self
            .agent_catalog_permissions(access, &[vec![action]])
            .await?[0])
    }

    pub async fn agent_catalog_permissions(
        &self,
        access: &str,
        tools: &[Vec<AgentAction>],
    ) -> Result<Vec<bool>, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Agent).await?;
        let live = live_agent_actions(&mut tx, &subject, None).await?;
        tx.commit().await?;
        Ok(tools
            .iter()
            .map(|actions| {
                live.as_ref()
                    .is_some_and(|live| actions.iter().any(|action| live.permits(*action)))
            })
            .collect())
    }

    /// Select an admitted role for the exact project. Admission rechecks the
    /// returned action under lock before any mutation is performed.
    pub async fn agent_project_action(
        &self,
        access: &str,
        project: &str,
        actions: &[AgentAction],
    ) -> Result<AgentAction, AuthError> {
        Ok(self
            .authorize_project_actions(access, project, actions)
            .await?
            .1)
    }

    async fn authorize_project_actions(
        &self,
        access: &str,
        project: &str,
        actions: &[AgentAction],
    ) -> Result<(Subject, AgentAction, i64), AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Agent).await?;
        let live = live_agent_actions(&mut tx, &subject, Some(project))
            .await?
            .ok_or(Error::Unauthorized)?;
        let action = actions
            .iter()
            .copied()
            .find(|action| live.permits(*action))
            .ok_or(Error::Unauthorized)?;
        tx.commit().await?;
        Ok((subject, action, live.generation))
    }

    /// Resolve only the caller's canonical journal row. The resulting
    /// method and scope select the authorization used to read the receipt.
    pub async fn receipt_address(
        &self,
        access: &str,
        locator: ReceiptLocator,
    ) -> Result<ReceiptAddress, AuthError> {
        self.read_context().receipt_address(access, locator).await
    }
    pub async fn hydrate_bound_receipt(
        &self,
        access: &str,
        address: &ReceiptAddress,
        action: Option<AgentAction>,
        receipt: &mut crate::admission::Receipt,
    ) -> Result<Option<&'static str>, AuthError> {
        self.read_context()
            .hydrate_bound_receipt(access, address, action, receipt)
            .await
    }
    pub async fn raw_bound_message(
        &self,
        access: &str,
        project: Option<&str>,
        receipt: &crate::admission::Receipt,
    ) -> Result<Option<Box<serde_json::value::RawValue>>, AuthError> {
        self.read_context()
            .raw_bound_message(access, project, receipt)
            .await
    }
    fn read_context(&self) -> checklist_store_identity_service::assembly::ReadContext<'_> {
        checklist_store_identity_service::assembly::ReadContext {
            primary: &self.store.primary,
            credentials: &self.credentials,
        }
    }
}

fn session_list_permitted(live: LiveAgentActions) -> bool {
    WORKSPACE_ROLES.into_iter().any(|role| {
        live.permits(AgentAction {
            role,
            ..read_action("session_list")
        })
    })
}

struct LiveAgentActions {
    project: String,
    generation: i64,
    permission: String,
    roles: Value,
    capabilities: [Value; 4],
}

fn contains_capability(values: &Value, name: &str) -> bool {
    values.get(name).is_some()
        || values
            .as_array()
            .is_some_and(|values| values.iter().any(|value| value == name))
}

impl LiveAgentActions {
    fn permits(&self, action: AgentAction) -> bool {
        contains_capability(&self.roles, action.role)
            && super::broker::workspace_permits(&self.permission, action.permission)
            && self
                .capabilities
                .iter()
                .all(|caps| contains_capability(caps, action.capability))
    }
}

async fn live_agent_actions(
    db: &mut PgConnection,
    subject: &Subject,
    project: Option<&str>,
) -> Result<Option<LiveAgentActions>, Error> {
    // scoped_snapshot already verified this session's exact live broker binding
    // in this transaction. Load the intersections once for the whole catalog.
    #[derive(sqlx::FromRow)]
    struct Grants {
        project: String,
        generation: i64,
        permission: String,
        roles: Value,
        attested: Value,
        agent: Value,
        workspace: Value,
        machine: Value,
    }
    let row: Option<Grants> = sqlx::query_as(
        "SELECT w.project_id::text AS project,g.generation::bigint,w.permission,b.attestation->'roles' AS roles,
            b.attestation->'capabilities' AS attested,g.capabilities AS agent,
            wc.capabilities AS workspace,m.capabilities AS machine
         FROM checklist.identity_broker_sessions b JOIN checklist.workspace_grants w ON w.id=b.workspace_id
         JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
         JOIN checklist.project_grants g ON g.project_id=w.project_id AND g.workspace_id=w.id
         JOIN checklist.project_grants m ON m.project_id=w.project_id AND m.issuer_id=w.machine_id
         WHERE b.session_id=$1 AND g.issuer_id=b.session_id AND ($2::text IS NULL OR w.project_id=$2)
           AND g.revoked_at IS NULL AND w.revoked_at IS NULL AND m.revoked_at IS NULL",
    )
    .bind(subject.issuer_id()).bind(project).fetch_optional(db).await?;
    Ok(row.map(|row| LiveAgentActions {
        project: row.project,
        generation: row.generation,
        permission: row.permission,
        roles: row.roles,
        capabilities: [row.attested, row.agent, row.workspace, row.machine],
    }))
}

fn read_action(method: &'static str) -> AgentAction {
    AgentAction {
        method,
        capability: method,
        role: "worker",
        permission: Permission::Read,
    }
}

pub enum CommunicationRead<'a> {
    Inbox(Option<&'a str>),
    Deliveries {
        project: &'a str,
        message: &'a str,
        task: Option<&'a str>,
        triage: Option<&'a str>,
    },
    Request {
        project: &'a str,
        request: &'a str,
    },
    Received(crate::communication::ReceivedQuery<'a>),
}

#[derive(Clone, sqlx::FromRow)]
pub struct ApprovalAttachment {
    pub project: String,
    pub task: String,
    pub attachment: String,
    pub bucket: String,
    pub key: String,
    pub size: i64,
    pub digest: Vec<u8>,
}

impl ApprovalAttachment {
    pub fn inspected(&self) -> crate::communication::InspectedAttachment<'_> {
        crate::communication::InspectedAttachment {
            project: &self.project,
            task: &self.task,
            attachment: &self.attachment,
            digest: &self.digest,
        }
    }
}

pub enum CommunicationProjection {
    Json(Value),
    Raw(Box<serde_json::value::RawValue>),
    View(ResourceView),
}

pub use checklist_store_identity_service::assembly::{ReceiptAddress, ReceiptLocator};
