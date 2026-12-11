use super::*;

const OWNER_CAPABILITIES: [BrowserCapability; 12] = {
    use BrowserCapability::*;
    [
        AgentsRead,
        EpicsRead,
        EventsRead,
        HumanRequestAnswer,
        HumanRequestCancel,
        HumanRequestSnooze,
        MediaRead,
        MessageSend,
        NeedsYouRead,
        ProjectsRead,
        TicketDetailRead,
        TicketsRead,
    ]
};

impl IdentityService {
    pub async fn owner_web_snapshot(
        &self,
        access: &str,
    ) -> Result<(Transaction<'static, Postgres>, BrowserRead), AuthError> {
        let (mut tx, installation) = self.primary.begin(Lane::Snapshot).await?;
        let epoch = installation.authority_epoch;
        let owner = self
            .check_access(&mut tx, access, Audience::Owner, epoch)
            .await?;
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT project_id::text,generation::bigint FROM checklist.project_grants
             WHERE issuer_id=$1 AND revoked_at IS NULL ORDER BY project_id",
        )
        .bind(owner.issuer_id())
        .fetch_all(&mut *tx)
        .await?;
        let grants = rows
            .into_iter()
            .map(|(project_id, generation)| BrowserProjectGrant {
                project_id,
                generation,
                capabilities: OWNER_CAPABILITIES.to_vec(),
            })
            .collect();
        Ok((
            tx,
            BrowserRead {
                audience: Audience::Owner,
                id: owner.issuer_id().to_owned(),
                principal: owner.principal().to_owned(),
                generation: owner.generation(),
                epoch,
                family_id: uuid::Uuid::nil(),
                grants,
            },
        ))
    }
}
