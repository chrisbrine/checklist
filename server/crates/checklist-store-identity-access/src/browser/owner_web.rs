use super::*;

type OwnerGrantRow = (String, i64, i64, i64, i64, bool);

impl IdentityService {
    pub async fn owner_web_snapshot(
        &self,
        access: &str,
    ) -> Result<(Transaction<'static, Postgres>, BrowserRead), AuthError> {
        let (mut tx, installation) = self.primary.begin(Lane::Snapshot).await?;
        let epoch = installation.authority_epoch;
        let owner = self.check_access(&mut tx, access, Audience::Owner, epoch).await?;
        let rows: Vec<OwnerGrantRow> = sqlx::query_as(
            "SELECT g.project_id::text,g.generation::bigint,p.revision::bigint,
                    p.policy_revision::bigint,p.taxonomy_revision::bigint,p.archived
             FROM checklist.project_grants g JOIN checklist.projects p ON p.id=g.project_id
             WHERE g.issuer_id=$1 AND g.revoked_at IS NULL ORDER BY g.project_id",
        )
        .bind(owner.issuer_id())
        .fetch_all(&mut *tx)
        .await?;
        let grants = rows
            .into_iter()
            .map(|(project_id, generation, project_revision, policy_revision, taxonomy_revision, project_archived)| {
                BrowserProjectGrant {
                    project_id,
                    generation,
                    capabilities: BrowserCapability::ALL.to_vec(),
                    project_revision,
                    policy_revision,
                    taxonomy_revision,
                    project_archived,
                }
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
                remaining_millis: 0,
            },
        ))
    }
}
