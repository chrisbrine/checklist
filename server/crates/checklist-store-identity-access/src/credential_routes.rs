use super::{
    AuthError, Challenge, Credentials, IdentityService, PairFinish, PairStart,
    ReauthenticateFinish, RefreshFinish,
};
use checklist_domain::identity::{Audience, MachineHost};
use checklist_store_admission::{Caller, IssuerKind};
use checklist_store_core::{Error, Lane};
use checklist_store_identity::CredentialIdentity;
use sqlx::{PgConnection, Postgres, Transaction};

/// Actor snapshot held by the request path after verifying a credential or locking
/// the existing persisted issuer binding for a scoped operation.
#[derive(Clone)]
pub struct Subject {
    audience: Audience,
    kind: IssuerKind,
    id: String,
    principal: String,
    generation: i64,
    epoch: i64,
}

impl Subject {
    pub fn audience(&self) -> Audience { self.audience }
    pub fn issuer_id(&self) -> &str { &self.id }
    pub fn principal(&self) -> &str { &self.principal }
    pub fn authority_epoch(&self) -> i64 { self.epoch }
    pub fn generation(&self) -> i64 { self.generation }

    pub fn caller(&self) -> Caller<'_> {
        Caller::Issuer {
            principal: &self.principal, id: &self.id, kind: self.kind,
            generation: self.generation, authority_epoch: self.epoch,
        }
    }

    pub fn from_credential(identity: CredentialIdentity) -> Result<Self, Error> {
        let kind = identity.native_issuer_kind()?;
        Ok(Self {
            audience: identity.audience, kind, id: identity.id,
            principal: identity.principal, generation: identity.generation, epoch: identity.epoch,
        })
    }
}

impl IdentityService {
    /// Keep the primary, issuer and bearer-family fences until the caller's
    /// protected operation commits. A detached subject is not bearer authority.
    pub async fn authenticate_transaction(
        &self, access: &str, audience: Audience,
    ) -> Result<(Transaction<'_, Postgres>, Subject), AuthError> {
        let (mut tx, installation) = self.primary.begin(Lane::Read).await?;
        let subject = self.check_access(&mut tx, access, audience, installation.authority_epoch).await?;
        Ok((tx, subject))
    }

    pub async fn authenticate(&self, access: &str, audience: Audience) -> Result<Subject, AuthError> {
        if let Some(subject) = self.scoped_mcp_subject(access, audience) {
            return Ok(subject);
        }
        self.credentials.authenticate(access, audience).await.and_then(|s| Ok(Subject::from_credential(s)?))
    }

    /// Verify primary continuity and bearer access on an already-open transaction
    /// without checking out a second connection from the pool.
    pub async fn authenticate_on(
        &self, db: &mut PgConnection, access: &str, audience: Audience,
    ) -> Result<Subject, AuthError> {
        let installation = checklist_store_core::check_identity(db, self.primary.identity(), Some(Lane::Read)).await;
        if matches!(installation, Err(Error::ContinuityUnproved)) {
            self.primary.block();
        }
        self.check_access(db, access, audience, installation?.authority_epoch).await
    }

    pub async fn check_access(
        &self, db: &mut PgConnection, access: &str, audience: Audience, epoch: i64,
    ) -> Result<Subject, AuthError> {
        self.credentials.check_access(db, access, audience, epoch).await.and_then(|s| Ok(Subject::from_credential(s)?))
    }

    pub async fn refresh_challenge(&self, refresh: &str) -> Result<Challenge, AuthError> {
        self.credentials.refresh_challenge(refresh).await
    }
    pub async fn finish_refresh(&self, refresh: &str, request: RefreshFinish) -> Result<Credentials, AuthError> {
        self.finish_refresh_reporting(refresh, request, None).await
    }
    pub async fn finish_refresh_reporting(
        &self, refresh: &str, request: RefreshFinish, host: Option<&MachineHost>,
    ) -> Result<Credentials, AuthError> {
        self.credentials.finish_refresh(refresh, request, host).await
    }
    pub async fn pair_challenge(&self, audience: Audience, request: PairStart) -> Result<Challenge, Error> {
        self.credentials.pair_challenge(audience, request).await
    }
    pub async fn finish_pair(&self, audience: Audience, request: PairFinish) -> Result<Credentials, Error> {
        self.credentials.finish_pair(audience, request).await
    }
    pub async fn reauth_challenge(&self, issuer_id: &str) -> Result<Challenge, Error> {
        self.credentials.reauth_challenge(issuer_id).await
    }
    pub async fn finish_reauth(&self, request: ReauthenticateFinish) -> Result<Credentials, Error> {
        self.credentials.finish_reauth(request).await
    }
}
