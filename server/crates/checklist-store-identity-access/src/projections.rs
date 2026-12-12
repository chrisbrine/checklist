use super::{AgentAction, AuthError, IdentityService, Subject};
use checklist_domain::identity::Audience;
use checklist_store_core::{Error, Lane};
use checklist_store_identity_service::assembly::session_views::{CursorKey, SessionPage};
use checklist_store_identity_service::assembly::{
    ReceiptAddress, ReceiptLocator,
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

    pub async fn session_list(
        &self,
        access: &str,
        project: &str,
        args: &Value,
        key: &CursorKey,
    ) -> Result<Value, ReadError> {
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
        let mut sessions = checklist_store_identity_service::assembly::session_views::session_rows(
            &mut tx,
            project,
            task,
            subject.audience() == Audience::Owner,
            &page,
        )
        .await?;
        describe_session_proof(&mut tx, &mut sessions).await?;
        tx.commit().await?;
        checklist_store_identity_service::assembly::session_views::session_projection(
            sessions, &page,
        )
    }
    pub async fn policy_preview(
        &self,
        access: &str,
        project: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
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
}

async fn describe_session_proof(
    db: &mut PgConnection,
    sessions: &mut [Value],
) -> Result<(), ReadError> {
    if sessions.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = sessions
        .iter()
        .map(|session| session["id"].as_str().ok_or(Error::Database(None)))
        .collect::<Result<_, _>>()?;
    let levels: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT checklist.native_proof_level(s.conversation_proof_location,b.attestation->>'binding_scope'),
                COALESCE(s.conversation_proof_location->>'binding',
                    CASE WHEN s.conversation_proof_location->>'proof_level'='app_level'
                         AND b.attestation->>'binding_scope'='claude_desktop' THEN 'exclusive_stdio' END)
         FROM unnest($1::text[]) WITH ORDINALITY input(id,idx)
         JOIN checklist.sessions s ON s.id=input.id
         LEFT JOIN checklist.identity_broker_sessions b ON b.session_id=s.id ORDER BY input.idx",
    )
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(Error::from)?;
    if levels.len() != sessions.len() {
        return Err(Error::Database(None).into());
    }
    for (session, (level, binding)) in sessions.iter_mut().zip(levels) {
        if let Some(level) = level {
            session["proof_level"] = json!(level);
        }
        if let Some(binding) = binding {
            session["binding"] = json!(binding);
        }
    }
    Ok(())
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
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Agent).await?;
        let live = live_actions::live_agent_actions(&mut tx, subject.issuer_id(), None).await?;
        tx.commit().await?;
        let permissions = tools
            .iter()
            .map(|actions| {
                live.as_ref()
                    .is_some_and(|live| actions.iter().any(|action| live.permits(*action)))
            })
            .collect();
        Ok((live.map(|actions| actions.project), permissions))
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

    pub async fn hydrate_bound_receipt(
        &self,
        access: &str,
        address: &ReceiptAddress,
        action: Option<AgentAction>,
        receipt: &mut checklist_store_admission::Receipt,
    ) -> Result<Option<&'static str>, AuthError> {
        self.read_context()
            .hydrate_bound_receipt(access, address, action, receipt)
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
    pub async fn compatibility_read(
        &self,
        access: &str,
        project: Option<&str>,
        method: &'static str,
        args: &Value,
    ) -> Result<Value, checklist_store_projects::ReadError> {
        self.read_context()
            .compatibility_read(access, project, method, args)
            .await
    }

    fn read_context(&self) -> checklist_store_identity_service::assembly::ReadContext<'_> {
        checklist_store_identity_service::assembly::ReadContext {
            primary: &self.primary,
            credentials: self.credentials(),
        }
    }
}
pub async fn bound_grants(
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
