use super::{AgentAction, AuthError, IdentityService, Subject};
use checklist_domain::identity::Audience;
use checklist_store_core::{Error, Lane, agent_actions::catalog_permissions_from};
use checklist_store_identity_service::assembly::session_views::{
    CursorKey, SessionPage, session_projection, session_rows,
};
use checklist_store_identity_service::assembly::{
    BoundReceiptError, BoundReceiptQuery, BoundReceiptRead, ReceiptAddress, ReceiptLocator,
    attachment_sources::{self, ApprovalAttachment},
    audience,
    live_actions::{self, read_action},
};
use checklist_store_projects::{
    ReadError, ResourceView, compatibility_policy::preview_policy, resource_etag,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

impl IdentityService {
    pub async fn delivery_host_status(
        &self,
        access: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let field = |name| checklist_store_projects::id(&args[name]);
        let project = field("project_id")?;
        let generation = args["authorization_generation"]
            .as_str()
            .and_then(|value| value.parse::<i64>().ok().filter(|n| n.to_string() == value))
            .filter(|generation| *generation > 0)
            .ok_or(Error::InvalidInput)?;
        let revision = args["expected_revision"]
            .as_i64()
            .filter(|rev| *rev > 0)
            .ok_or(Error::InvalidInput)?;
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Owner).await?;
        bound_grants(&mut tx, &subject, Some(project), None).await?;
        let data = sqlx::query_scalar(include_str!("delivery_host_status.sql"))
            .bind(project)
            .bind(field("task_id")?)
            .bind(field("session_id")?)
            .bind(field("installation")?)
            .bind(generation)
            .bind(revision)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| ReadError::Rule("SESSION_TARGET_CHANGED", json!({})))?;
        tx.commit().await?;
        Ok(data)
    }

    pub fn session_list<'a>(
        &'a self, access: &'a str, project: &'a str, args: &'a Value, key: &'a CursorKey,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, ReadError>> + Send + 'a>> {
        Box::pin(self.session_list_inner(access, project, args, key))
    }
    async fn session_list_inner(&self, access: &str, project: &str, args: &Value, key: &CursorKey) -> Result<Value, ReadError> {
        let page = SessionPage::parse(args, key, access)?;
        let task = args
            .get("task_id")
            .map(checklist_store_projects::id)
            .transpose()?;
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        live_actions::authorize_session_list(
            &mut tx,
            &super::owner::credential_identity(&subject),
            project,
        )
        .await?;
        let mut sessions = session_rows(
            &mut tx,
            project,
            task,
            subject.audience() == Audience::Owner,
            &page,
        )
        .await?;
        live_actions::describe_session_proof(&mut tx, &mut sessions).await?;
        tx.commit().await?;
        session_projection(sessions, &page)
    }
    pub fn policy_preview<'a>(
        &'a self, access: &'a str, project: &'a str, args: &'a Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, ReadError>> + Send + 'a>> {
        Box::pin(self.policy_preview_inner(access, project, args))
    }
    async fn policy_preview_inner(&self, access: &str, project: &str, args: &Value) -> Result<Value, ReadError> {
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        bound_grants(
            &mut tx,
            &subject,
            Some(project),
            Some(read_action("policy_preview")),
        )
        .await?;
        let current = checklist_store_projects::project(&mut tx, project).await?;
        let result = preview_policy(&mut tx, project, &current, args).await?;
        tx.commit().await?;
        Ok(result)
    }

    pub async fn my_work(
        &self,
        access: &str,
        args: &Value,
        key: &[u8; 32],
    ) -> Result<Value, ReadError> {
        self.my_work_with_cursor(access, args, key, None).await
    }

    pub fn my_work_with_cursor<'a>(
        &'a self, access: &'a str, args: &'a Value, key: &'a [u8; 32], cursor: Option<&'a CursorKey>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, ReadError>> + Send + 'a>> {
        Box::pin(self.my_work_with_cursor_inner(access, args, key, cursor))
    }
    async fn my_work_with_cursor_inner(&self, access: &str, args: &Value, key: &[u8; 32], cursor: Option<&CursorKey>) -> Result<Value, ReadError> {
        use checklist_store_agent_service::my_work::{MyWorkCaller, MyWorkQuery, read_my_work};
        use checklist_store_identity_service::activity::{
            ChangesCursorOrigin, ChangesScopeTarget, mint_scoped_changes_continuation,
        };
        let query = MyWorkQuery::from_args(args)?;
        let aud = audience(access)?;
        let (mut tx, s) = self.scoped_snapshot(access, aud).await?;
        let projects = live_actions::authorize_my_work(
            &mut tx,
            &super::owner::credential_identity(&s),
            query.project_id,
        )
        .await?;
        let caller = MyWorkCaller {
            session_id: s.issuer_id(),
            generation: s.generation(),
            authority_epoch: s.authority_epoch(),
            identity: self.primary.identity(),
            projects: &projects,
        };
        let mut result = read_my_work(&mut tx, caller, query, key).await?;
        if let Some(ck) = cursor {
            let target = ChangesScopeTarget::MyWork {
                project_id: query.project_id,
                session_id: s.issuer_id(),
            };
            result["changes_continuation"] = mint_scoped_changes_continuation(
                &self.read_context(),
                &mut tx,
                (access, aud),
                ck,
                (target, ChangesCursorOrigin::MyWork),
            )
            .await?;
        }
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
        let (mut tx, _) = self.primary.begin(Lane::Snapshot).await?;
        let capability =
            attachment_sources::upload_commit_capability(&mut tx, project, issuer, upload).await?;
        tx.commit().await.map_err(Error::from)?;
        Ok(capability)
    }

    pub async fn approval_attachment(
        &self,
        access: &str,
        project: &str,
        request: &str,
        revision: i64,
    ) -> Result<Option<ApprovalAttachment>, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Owner).await?;
        bound_grants(&mut tx, &subject, Some(project), None).await?;
        let candidate =
            attachment_sources::approval_attachment(&mut tx, project, request, revision).await?;
        tx.commit().await?;
        Ok(candidate)
    }

    pub async fn orchestrator_projection(&self, access: &str) -> Result<ResourceView, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Owner).await?;
        let data: Option<Value> = sqlx::query_scalar(include_str!("orchestrator_projection.sql"))
            .fetch_optional(&mut *tx)
            .await?;
        let data = data.unwrap_or_else(|| json!({"revision":0,"designation":null}));
        let etag = resource_etag(
            &json!([
                self.primary.identity().server_id,
                self.primary.identity().incarnation,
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
        let (_, permissions) = self
            .agent_catalog_permissions(access, &[vec![action]])
            .await?;
        Ok(permissions[0])
    }

    pub async fn agent_catalog_permissions(
        &self,
        access: &str,
        tools: &[Vec<AgentAction>],
    ) -> Result<(Option<String>, Vec<bool>), AuthError> {
        if let Some(entry) = self.scoped_mcp_entry(access) {
            return Ok(entry.catalog_permissions(tools));
        }
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Agent).await?;
        let live = live_actions::live_agent_actions(&mut tx, subject.issuer_id(), None).await?;
        tx.commit().await?;
        Ok(catalog_permissions_from(live.as_ref(), tools))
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

    pub async fn receipt_response_coverage(
        &self,
        access: &str,
        address: &ReceiptAddress,
        actions: Option<&[AgentAction]>,
    ) -> Result<impl Eq + Send + Sync + use<>, AuthError> {
        self.read_context()
            .receipt_response_coverage(access, address, actions)
            .await
    }

    pub async fn read_bound_receipt(
        &self,
        query: BoundReceiptQuery<'_>,
        actions_for: impl FnOnce(&str) -> Vec<AgentAction>,
        on_authorized: impl FnOnce(),
    ) -> Result<BoundReceiptRead, BoundReceiptError> {
        self.read_context()
            .read_bound_receipt(query, actions_for, on_authorized)
            .await
    }
    pub async fn raw_bound_message(
        &self,
        access: &str,
        project: Option<&str>,
        receipt: &checklist_store_admission::Receipt,
    ) -> Result<Option<Box<serde_json::value::RawValue>>, AuthError> {
        self.read_context()
            .raw_bound_message(access, project, receipt)
            .await
    }
    pub fn compatibility_read<'a>(
        &'a self, access: &'a str, project: Option<&'a str>, method: &'static str, args: &'a Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, checklist_store_projects::ReadError>> + Send + 'a>> {
        Box::pin(self.compatibility_read_inner(access, project, method, args))
    }
    async fn compatibility_read_inner(&self, access: &str, project: Option<&str>, method: &'static str, args: &Value) -> Result<Value, checklist_store_projects::ReadError> {
        self.read_context()
            .compatibility_read(access, project, method, args)
            .await
    }

    pub(crate) fn read_context(
        &self,
    ) -> checklist_store_identity_service::assembly::ReadContext<'_> {
        checklist_store_identity_service::assembly::ReadContext {
            primary: &self.primary,
            credentials: self.credentials(),
        }
    }
}
pub(crate) async fn bound_grants(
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
