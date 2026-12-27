mod operator;
mod owner;
mod owner_web;
mod scope;

use crate::{AuthError, IdentityService};
use checklist_domain::identity::{Audience, BrowserCapability};
use checklist_store_core::{Error, Identity, Lane};
use checklist_store_identity_service::activity::{ActivityRequest, AuthorizeActivity, Coverage};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub use checklist_store_identity::browser::BrowserPeer;
use scope::browser_grants;
pub use scope::coverage;

#[derive(Serialize)]
pub struct BrowserProjectGrant {
    pub project_id: String,
    pub generation: i64,
    pub capabilities: Vec<BrowserCapability>,
    #[serde(skip_serializing)]
    pub project_revision: i64,
    #[serde(skip_serializing)]
    pub policy_revision: i64,
    #[serde(skip_serializing)]
    pub taxonomy_revision: i64,
    #[serde(skip_serializing)]
    pub project_archived: bool,
}

/// Scope for browser DTO projections, verified against the request audience.
pub struct BrowserRead {
    audience: Audience,
    id: String,
    principal: String,
    generation: i64,
    epoch: i64,
    family_id: uuid::Uuid,
    grants: Vec<BrowserProjectGrant>,
    remaining_millis: u64,
}

impl BrowserRead {
    pub fn is_owner(&self) -> bool {
        self.audience == Audience::Owner
    }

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

    pub fn require_active(
        &self,
        project: &str,
        capability: BrowserCapability,
    ) -> Result<(), Error> {
        if self.grants.iter().any(|grant| {
            !grant.project_archived
                && grant.project_id == project
                && grant.capabilities.contains(&capability)
        }) {
            Ok(())
        } else {
            Err(Error::Unauthorized)
        }
    }

    pub fn projects_state(&self) -> Vec<(&str, i64, bool)> {
        self.grants
            .iter()
            .map(|g| (g.project_id.as_str(), g.project_revision, g.project_archived))
            .collect()
    }

    pub fn binding(&self, identity: Identity) -> Value {
        json!([
            identity.server_id,
            identity.incarnation,
            self.epoch,
            self.audience,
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
            .check_browser_access(&mut tx, access, peer, (installation.authority_epoch, true))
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
                (installation.authority_epoch, false),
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
        (epoch, include_archived): (i64, bool),
    ) -> Result<BrowserRead, AuthError> {
        let (identity, family_id, remaining_millis) = self
            .credentials
            .check_browser_session(db, access, peer, epoch)
            .await?;
        let grants = browser_grants(db, &identity.id, include_archived).await?;
        Ok(BrowserRead {
            audience: Audience::Browser,
            id: identity.id,
            principal: identity.principal,
            generation: identity.generation,
            epoch,
            family_id,
            grants,
            remaining_millis,
        })
    }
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
        let now = Instant::now();
        let (tx, reader) = identity
            .browser_snapshot(&request.access, request.peer())
            .await?;
        coverage(&reader, project.as_deref(), true)?;
        if reader.remaining_millis == 0 {
            return Err(AuthError::Unauthenticated);
        }
        let expires = now + Duration::from_millis(reader.remaining_millis);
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
            .check_browser_access(db, &self.request.access, self.request.peer(), (epoch, false))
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
