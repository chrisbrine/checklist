use super::*;
use checklist_store_media_authoring::lists::PendingSnapshot;

impl AuthoringAccess<'_> {
    pub fn read_media<'a>(
        &'a self, access: &'a str, method: Method, project: &'a str, args: &'a Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ResourceView, Fault>> + Send + 'a>> {
        Box::pin(self.read_media_inner(access, method, project, args))
    }
    async fn read_media_inner(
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
        let request = MediaRequest {
            access,
            method,
            project,
            args,
        };
        let (mut db, installation) = self.primary.begin(Lane::Snapshot).await?;
        let (subject, grant) = self
            .authorize_media_scope(
                &mut db,
                &request,
                audience,
                installation.authority_epoch,
                Permission::Read,
            )
            .await?;
        let auth = self.media_binding(&subject, project, grant);
        let mut pending: Option<PendingSnapshot> = None;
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
        let pending = pending_snapshot(&mut db, project, pending).await?;
        db.commit().await?;
        if let Some((snapshot, observed_removal)) = pending {
            self.save_media_snapshot(
                project,
                installation.authority_epoch,
                snapshot,
                observed_removal,
            )
            .await?;
        }
        Ok(ResourceView { data, etag })
    }
    async fn save_media_snapshot(
        &self,
        project: &str,
        epoch: i64,
        snapshot: PendingSnapshot,
        observed_removal: i64,
    ) -> Result<(), Fault> {
        let (mut db, current) = self.primary.begin(Lane::Write).await?;
        if current.authority_epoch != epoch {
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
        Ok(())
    }
}
async fn pending_snapshot(
    db: &mut PgConnection,
    project: &str,
    pending: Option<PendingSnapshot>,
) -> Result<Option<(PendingSnapshot, i64)>, Fault> {
    let Some(snapshot) = pending else {
        return Ok(None);
    };
    let epoch: i64 = sqlx::query_scalar(
        "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1",
    )
    .bind(project)
    .fetch_one(db)
    .await?;
    Ok(Some((snapshot, epoch)))
}
