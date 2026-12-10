use super::*;
use crate::identity::owner::credential_identity;
use checklist_store_identity_service::assembly::keys::authorize_and_resolve_deliveries;

impl IdentityService {
    pub async fn communication_read(
        &self,
        access: &str,
        query: CommunicationRead<'_>,
    ) -> Result<CommunicationProjection, ReadError> {
        self.communication_read_bounded(access, query, None).await
    }

    pub async fn communication_read_bounded(
        &self,
        access: &str,
        query: CommunicationRead<'_>,
        inbox_budget: Option<crate::communication::InboxBudget>,
    ) -> Result<CommunicationProjection, ReadError> {
        use crate::communication as comm;
        let audience = audience(access)?;
        let (mut tx, subject, carry_deferred) = if matches!(&query, CommunicationRead::Inbox(_)) {
            let inbox = self.inbox_snapshot(access, audience).await?;
            (inbox.tx, inbox.caller, inbox.carry_deferred)
        } else {
            let (tx, subject) = self.scoped_snapshot(access, audience).await?;
            (tx, subject, false)
        };
        let projection = match query {
            CommunicationRead::Inbox(project) => {
                self.inbox_projection(&mut tx, &subject, project, inbox_budget, carry_deferred)
                    .await?
            }
            CommunicationRead::Deliveries {
                project,
                message,
                task,
                triage,
            } => {
                let (task, triage) = authorize_and_resolve_deliveries(
                    &mut tx, &credential_identity(&subject), project, task, triage,
                ).await?;
                CommunicationProjection::Json(
                    comm::delivery_list(&mut tx, project, message, task.as_deref(), triage.as_deref(), &subject).await?,
                )
            }
            CommunicationRead::Request { project, request } => {
                grants(&mut tx, &subject, Some(project), None).await?;
                let data = comm::request_get(&mut tx, &subject, project, request).await?;
                CommunicationProjection::Json(
                    crate::owner_inbox::request_detail(&mut tx, data).await?,
                )
            }
            CommunicationRead::Received(query) => {
                let key = self.credentials().received_cursor_key();
                CommunicationProjection::View(
                    comm::received(&mut tx, &subject, query, key.as_ref())
                        .await?
                        .view,
                )
            }
        };
        tx.commit().await?;
        Ok(projection)
    }

    pub async fn received_body<P: Send>(
        &self,
        access: &str,
        session: &str,
        project: &str,
        message: &str,
        reserve: impl FnOnce(usize) -> Option<P> + Send,
    ) -> Result<(String, P), ReadError> {
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        let body = crate::communication::received_body(
            &mut tx, &subject, session, project, message, reserve,
        )
        .await?;
        tx.commit().await?;
        Ok(body)
    }

    async fn inbox_projection(
        &self,
        db: &mut PgConnection,
        subject: &Subject,
        project: Option<&str>,
        inbox_budget: Option<crate::communication::InboxBudget>,
        carry_deferred: bool,
    ) -> Result<CommunicationProjection, ReadError> {
        use crate::communication as comm;

        if subject.audience() != Audience::Agent {
            return Err(Error::Unauthorized.into());
        }
        let eligible: Vec<_> = live_agent_actions(db, subject, None)
            .await?
            .filter(|live| {
                comm::pickup_actions("session_inbox")
                    .into_iter()
                    .any(|action| live.permits(action))
            })
            .map(|live| live.project)
            .into_iter()
            .collect();
        let current = if !eligible.is_empty() {
            comm::current_designation(db, subject).await?
        } else {
            None
        };
        let designated = current.is_some_and(|current| eligible.contains(&current.home_project));
        let result = comm::bounded_inbox(
            db,
            subject,
            comm::InboxSelection {
                explicit_project: project,
                eligible_projects: &eligible,
                designated,
                native_recovery: Vec::new(),
                carry_deferred,
            },
            inbox_budget.unwrap_or_default(),
        )
        .await?;
        Ok(CommunicationProjection::Raw(result))
    }
}
