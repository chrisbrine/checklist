use super::*;

pub struct ActivityAuthority {
    identity: Arc<IdentityService>,
    access: String,
    audience: Audience,
}

impl ActivityAuthority {
    pub fn new(identity: Arc<IdentityService>, access: &str) -> Result<Self, AuthError> {
        Ok(Self {
            identity,
            access: access.to_owned(),
            audience: audience(access)?,
        })
    }
}

impl AuthorizeActivity for ActivityAuthority {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        request: ActivityRequest<'_>,
    ) -> Result<Coverage, Error> {
        let context = checklist_store_identity_service::assembly::ReadContext {
            primary: &self.identity.store.primary,
            credentials: self.identity.credentials(),
        };
        context
            .authorize_activity(db, &self.access, self.audience, request)
            .await
            .map(Coverage::from_authorized)
    }
}

impl Store {
    pub async fn public_authority_epoch(&self) -> Result<i64, Error> {
        let (tx, installation) = self.begin(Lane::Read).await?;
        tx.commit().await?;
        Ok(installation.authority_epoch)
    }

    pub fn workspace_bootstrap<'a>(
        &'a self,
        authority: &'a ActivityAuthority,
        key: &'a CursorKey,
    ) -> futures_util::future::BoxFuture<'a, Result<(String, Value), Error>> {
        Box::pin(self.activity_bootstrap(authority, key, workspace_projects))
    }
}

async fn workspace_projects(db: &mut PgConnection, coverage: &Coverage) -> Result<Value, Error> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'project_id',id,'name',name,'revision',revision,
             'key_prefix',key_prefix,'archived',archived,'context_revision',context_revision)
         FROM checklist.projects WHERE id::text=ANY($1) AND NOT archived ORDER BY storage_order",
    )
    .bind(coverage.project_ids())
    .fetch_all(db)
    .await?;
    Ok(json!({"projects":rows}))
}
