mod operator;

use crate::{AuthError, IdentityService};
use checklist_domain::identity::{Audience, BrowserCapability, browser_capabilities_valid};
use checklist_store_core::{Error, Identity, Lane};
use checklist_store_identity_service::activity::{
    ActivityRequest, ActivitySubject, AuthorizeActivity, Coverage,
};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub use checklist_store_identity::browser::BrowserPeer;

#[derive(Serialize)]
pub struct BrowserProjectGrant {
    pub project_id: String,
    pub generation: i64,
    pub capabilities: Vec<BrowserCapability>,
}

/// Only browser token verification with the matching gateway headers can
/// produce this scope. It cannot become a native Subject or Caller.
pub struct BrowserRead {
    id: String,
    generation: i64,
    epoch: i64,
    family_id: uuid::Uuid,
    grants: Vec<BrowserProjectGrant>,
}

impl BrowserRead {
    pub fn issuer_id(&self) -> &str {
        &self.id
    }

    pub fn generation(&self) -> i64 {
        self.generation
    }

    pub fn epoch(&self) -> i64 {
        self.epoch
    }

    pub fn family_id(&self) -> uuid::Uuid {
        self.family_id
    }

    pub fn grants(&self) -> &[BrowserProjectGrant] {
        &self.grants
    }

    pub fn require(&self, project: &str, capability: BrowserCapability) -> Result<(), Error> {
        if self
            .grants
            .iter()
            .any(|grant| grant.project_id == project && grant.capabilities.contains(&capability))
        {
            Ok(())
        } else {
            Err(Error::Unauthorized)
        }
    }

    pub fn binding(&self, identity: Identity) -> Value {
        json!([
            identity.server_id,
            identity.incarnation,
            self.epoch,
            Audience::Browser,
            self.id,
            self.generation,
            self.grants
        ])
    }
}

impl IdentityService {
    pub async fn browser_snapshot(
        &self,
        access: &str,
        peer: BrowserPeer<'_>,
    ) -> Result<(Transaction<'static, Postgres>, BrowserRead), AuthError> {
        let (mut tx, installation) = self.primary.begin(Lane::Snapshot).await?;
        let reader = self
            .check_browser_access(&mut tx, access, peer, installation.authority_epoch)
            .await?;
        Ok((tx, reader))
    }

    pub async fn browser_media_scope(
        &self,
        request: &BrowserRequest,
    ) -> Result<(Transaction<'static, Postgres>, BrowserRead, Identity), AuthError> {
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        let reader = self
            .check_browser_access(
                &mut tx,
                &request.access,
                request.peer(),
                installation.authority_epoch,
            )
            .await?;
        Ok((tx, reader, self.primary.identity()))
    }

    pub async fn browser_media_expiry(
        &self,
        db: &mut PgConnection,
        request: &BrowserRequest,
    ) -> Result<Instant, AuthError> {
        let now = Instant::now();
        let millis = self
            .credentials
            .browser_access_millis(db, &request.access)
            .await?;
        Ok(now + Duration::from_millis(millis))
    }

    pub async fn browser_release_transaction(
        &self,
    ) -> Result<(Transaction<'static, Postgres>, Identity), AuthError> {
        let (tx, _) = self.primary.begin(Lane::Write).await?;
        Ok((tx, self.primary.identity()))
    }

    pub async fn inspect_bearer(&self, access: &str) -> Result<Audience, AuthError> {
        let (mut tx, installation) = self.primary.begin(Lane::Read).await?;
        let audience = self
            .credentials
            .inspect_bearer(&mut tx, access, installation.authority_epoch)
            .await?;
        tx.commit().await?;
        Ok(audience)
    }

    async fn check_browser_access(
        &self,
        db: &mut PgConnection,
        access: &str,
        peer: BrowserPeer<'_>,
        epoch: i64,
    ) -> Result<BrowserRead, AuthError> {
        let (identity, family_id) = self
            .credentials
            .check_browser_credential(db, access, epoch)
            .await?;
        self.credentials
            .check_browser_peer(db, &identity, peer)
            .await?;
        let grants = browser_grants(db, &identity.id).await?;
        Ok(BrowserRead {
            id: identity.id,
            generation: identity.generation,
            epoch,
            family_id,
            grants,
        })
    }
}

async fn browser_grants(
    db: &mut PgConnection,
    issuer: &str,
) -> Result<Vec<BrowserProjectGrant>, AuthError> {
    let rows: Vec<(String, i64, Option<String>, Value)> = sqlx::query_as(
        "SELECT g.project_id::text,g.generation::bigint,g.workspace_id::text,g.capabilities::jsonb
         FROM checklist.project_grants g JOIN checklist.projects p ON p.id=g.project_id
         WHERE g.issuer_id=$1 AND g.revoked_at IS NULL AND NOT p.archived ORDER BY g.project_id LIMIT 33",
    )
    .bind(issuer)
    .fetch_all(db)
    .await?;
    if rows.len() > 32 {
        return Err(Error::Unauthorized.into());
    }
    rows.into_iter().map(decode_grant).collect()
}

fn decode_grant(
    (project_id, generation, workspace, encoded): (String, i64, Option<String>, Value),
) -> Result<BrowserProjectGrant, AuthError> {
    let capabilities: Vec<_> = serde_json::from_value(encoded).map_err(|_| Error::Unauthorized)?;
    if workspace.is_some()
        || !browser_capabilities_valid(&capabilities)
        || capabilities.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(Error::Unauthorized.into());
    }
    Ok(BrowserProjectGrant {
        project_id,
        generation,
        capabilities,
    })
}

#[derive(Clone)]
pub struct BrowserRequest {
    pub access: String,
    pub login: String,
    pub origin: String,
    pub session: String,
}

impl BrowserRequest {
    pub fn peer(&self) -> BrowserPeer<'_> {
        BrowserPeer {
            login: &self.login,
            origin: &self.origin,
            session: &self.session,
        }
    }
}

pub struct BrowserActivity {
    identity: Arc<IdentityService>,
    request: BrowserRequest,
    project: Option<String>,
    expires: Instant,
}

impl BrowserActivity {
    pub async fn new(
        identity: Arc<IdentityService>,
        request: BrowserRequest,
        project: Option<String>,
    ) -> Result<Self, AuthError> {
        let (mut tx, reader) = identity
            .browser_snapshot(&request.access, request.peer())
            .await?;
        coverage(&reader, project.as_deref(), true)?;
        let now = Instant::now();
        let remaining = identity
            .credentials
            .browser_access_millis(&mut tx, &request.access)
            .await?;
        let expires = now + Duration::from_millis(remaining);
        tx.commit().await?;
        Ok(Self {
            identity,
            request,
            project,
            expires,
        })
    }

    pub fn expires(&self) -> Instant {
        self.expires
    }

    async fn reader(&self, db: &mut PgConnection) -> Result<BrowserRead, AuthError> {
        let epoch: i64 = sqlx::query_scalar(
            "SELECT authority_epoch::bigint FROM checklist.installation WHERE singleton",
        )
        .fetch_one(&mut *db)
        .await?;
        self.identity
            .check_browser_access(db, &self.request.access, self.request.peer(), epoch)
            .await
    }
}

impl AuthorizeActivity for BrowserActivity {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        request: ActivityRequest<'_>,
    ) -> Result<Coverage, Error> {
        if request.method != "events" || request.project.is_some() {
            return Err(Error::Unauthorized);
        }
        let reader = self.reader(db).await?;
        coverage(&reader, self.project.as_deref(), true)
    }
}

pub fn coverage(
    reader: &BrowserRead,
    project: Option<&str>,
    required: bool,
) -> Result<Coverage, Error> {
    if let Some(id) = project {
        reader.require(id, BrowserCapability::EventsRead)?;
    }
    let scope: Vec<_> = reader
        .grants()
        .iter()
        .filter(|grant| project.is_none_or(|id| grant.project_id == id))
        .filter(|grant| grant.capabilities.contains(&BrowserCapability::EventsRead))
        .map(|grant| {
            (
                grant.project_id.clone(),
                grant.generation,
                grant.capabilities.clone(),
            )
        })
        .collect();
    if required && scope.is_empty() {
        return Err(Error::Unauthorized);
    }
    let subject = ActivitySubject {
        audience: Audience::Browser,
        id: reader.issuer_id().to_owned(),
        principal: reader.issuer_id().to_owned(),
        generation: reader.generation(),
        epoch: reader.epoch(),
    };
    Coverage::browser(subject, scope, project)
}
