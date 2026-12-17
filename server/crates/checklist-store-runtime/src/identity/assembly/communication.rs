use super::*;
use crate::identity::owner::credential_identity;
use checklist_store_identity_service::assembly::{
    keys::authorized_deliveries, live_actions::authorize_project_read,
};

async fn human_request_projection(
    db: &mut PgConnection, subject: &Subject, project: &str, request: &str,
) -> Result<CommunicationProjection, ReadError> {
    use checklist_store_communication_service::communication as cs;
    let caller = credential_identity(subject);
    authorize_project_read(db, &caller, project, "human_request_get", &["worker", "reviewer", "orchestrator"]).await?;
    let data = cs::request_get(db, &caller, project, request).await?;
    let mut detail = crate::owner_inbox::request_detail(db, data).await?;
    if subject.audience() != Audience::Owner { cs::prepare_agent_request_view(&mut detail); }
    Ok(CommunicationProjection::Json(detail))
}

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
        inbox_budget: Option<crate::communication::InboxOptions<'_>>,
    ) -> Result<CommunicationProjection, ReadError> {
        use crate::communication as comm;
        let audience = audience(access)?;
        let (mut tx, subject, carry_deferred) = if let CommunicationRead::Inbox(project) = &query {
            let inbox = self
                .inbox_snapshot(access, audience, *project, true)
                .await?;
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
                let caller = credential_identity(&subject);
                let data =
                    authorized_deliveries(&mut tx, &caller, project, message, (task, triage))
                        .await?;
                CommunicationProjection::Json(data)
            }
            CommunicationRead::Request { project, request } => {
                human_request_projection(&mut tx, &subject, project, request).await?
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
        inbox_budget: Option<crate::communication::InboxOptions<'_>>,
        carry_deferred: bool,
    ) -> Result<CommunicationProjection, ReadError> {
        use crate::communication as comm;

        if subject.audience() != Audience::Agent {
            return Err(Error::Unauthorized.into());
        }
        let eligible: Vec<_> = live_actions::live_agent_actions_all(db, subject.issuer_id())
            .await?
            .into_iter()
            .filter(|live| {
                comm::pickup_actions("session_inbox")
                    .into_iter()
                    .any(|action| live.permits(action))
            })
            .map(|live| live.project)
            .collect();
        let current = if !eligible.is_empty() {
            comm::current_designation(db, subject).await?
        } else {
            None
        };
        let designated = current.is_some_and(|current| eligible.contains(&current.home_project));
        let key = self.credentials().received_cursor_key();
        let (budget, page) = inbox_budget.unwrap_or_default();
        let result = checklist_store_communication_service::communication::bounded_inbox(
            db,
            &credential_identity(subject),
            comm::InboxSelection {
                explicit_project: project,
                eligible_projects: &eligible,
                designated,
                native_recovery: Vec::new(),
                carry_deferred,
                page: page.map(|query| comm::InboxPageInput {
                    project,
                    query,
                    key: key.as_ref(),
                }),
            },
            budget,
        )
        .await?;
        Ok(CommunicationProjection::Raw(result))
    }
}
