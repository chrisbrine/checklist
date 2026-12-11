mod hold;
mod release;
mod selection;
mod source;

use checklist_domain::{
    browser_media::{self as wire, FORMAT_BYTES, Lease, Resolved, Selector},
    browser_selector,
    identity::Digest,
};
use checklist_object_operations::versions::{Error as ObjectError, Objects, hash_bytes};
use checklist_store_core::{AuthError, DraftReadiness, Error, Identity};
use checklist_store_identity_access::{
    IdentityService,
    browser::{BrowserRead, BrowserRequest},
};
use hold::{BrowserGrant, BrowserIssuer, BrowserReceipt, browser_read};
use release::{BrowserRelease, ReleaseAuthority, release};
use sqlx::{Postgres, Transaction};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
pub struct BrowserMedia {
    identity: Arc<IdentityService>,
    objects: Option<Arc<Objects>>,
    draft_readiness: DraftReadiness,
}

impl BrowserMedia {
    pub fn new(
        identity: Arc<IdentityService>,
        objects: Option<Arc<Objects>>,
        draft_readiness: DraftReadiness,
    ) -> Self {
        Self {
            identity,
            objects,
            draft_readiness,
        }
    }

    pub async fn resolve(
        &self,
        auth: &BrowserRequest,
        selector: &Selector,
    ) -> Result<Resolved, AuthError> {
        let (mut db, reader, _) = self.identity.browser_media_scope(auth).await?;
        let scope = selection::Scope::new(&mut db, &reader, selector).await?;
        let (_, resolved) = scope.resolve(&mut db, self.draft_readiness).await?;
        db.commit().await?;
        Ok(resolved)
    }

    pub async fn lease(
        &self,
        auth: &BrowserRequest,
        selector: Selector,
        range: Option<(u64, u64)>,
    ) -> Result<Lease, AuthError> {
        let (mut db, reader, installation) = self.identity.browser_media_scope(auth).await?;
        let scope = selection::Scope::new(&mut db, &reader, &selector).await?;
        let objects = self.objects.as_ref().ok_or(Error::Fenced)?;
        let (object, resolved) = scope.resolve(&mut db, self.draft_readiness).await?;
        let issuer = BrowserIssuer {
            id: reader.issuer_id(),
            family_id: reader.family_id(),
            authority: scope.authority(&reader, installation.incarnation),
            server_id: installation.server_id,
            session_digest: session_digest(&auth.session),
        };
        let grant = BrowserGrant {
            project: scope.project(),
            parent: scope.parent(),
            object: &object,
            range,
            format_bytes: FORMAT_BYTES,
        };
        let receipt = browser_read(objects, &mut db, &issuer, grant)
            .await
            .map_err(object_error)?;
        db.commit().await?;
        Ok(projection(receipt, resolved, object, selector))
    }

    pub async fn release(
        &self,
        input: &wire::Release,
        auth: Result<&BrowserRequest, &str>,
    ) -> Result<wire::Closed, AuthError> {
        let project = check_hold(&input.project_id, &input.hold_id)?;
        let (mut db, deployment, authority) = self.release_scope(&input.issuer_id, auth).await?;
        let retention_active = release(
            &mut db,
            BrowserRelease {
                issuer: &input.issuer_id,
                project: &project,
                hold: &input.hold_id,
                deployment: (deployment.server_id, deployment.incarnation),
                authority,
            },
        )
        .await
        .map_err(object_error)?;
        db.commit().await?;
        Ok(wire::Closed {
            admissions_closed: true,
            retention_active,
        })
    }

    async fn release_scope<'a>(
        &self,
        issuer: &str,
        auth: Result<&BrowserRequest, &'a str>,
    ) -> Result<
        (
            Transaction<'static, Postgres>,
            Identity,
            ReleaseAuthority<'a>,
        ),
        AuthError,
    > {
        let request = match auth {
            Ok(request) => request,
            Err(secret) => {
                let (db, deployment) = self.identity.browser_release_transaction().await?;
                return Ok((db, deployment, ReleaseAuthority::Secret(secret)));
            }
        };
        let (db, reader, deployment) = self.identity.browser_media_scope(request).await?;
        if reader.issuer_id() != issuer {
            return Err(Error::Unauthorized.into());
        }
        Ok((db, deployment, ReleaseAuthority::Reader))
    }

    pub async fn check(
        &self,
        auth: &BrowserRequest,
        hold: &wire::Authority,
    ) -> Result<std::time::Instant, AuthError> {
        let project = check_hold(&hold.project_id, &hold.hold_id)?;
        let sha256 = watch_digest(hold)?;
        let identity = &self.identity;
        let (mut db, reader, _) = identity.browser_media_scope(auth).await?;
        use checklist_domain::identity::BrowserCapability::{MediaRead, ProjectsRead};
        reader.require(&project, MediaRead)?;
        reader.require(&project, ProjectsRead)?;
        require_binding(&mut db, &reader, &project, hold, &auth.session, &sha256).await?;
        let expiry = identity.browser_media_expiry(&mut db, auth).await?;
        db.commit().await?;
        Ok(expiry)
    }
}

fn watch_digest(hold: &wire::Authority) -> Result<[u8; 32], Error> {
    if hold.grant_id.is_nil()
        || hold.object_id.is_nil()
        || hold.object_version <= 0
        || !wire::sha256_valid(&hold.sha256)
    {
        return Err(Error::InvalidInput);
    }
    hash_bytes(&hold.sha256).map_err(object_error)
}

async fn require_binding(
    db: &mut sqlx::PgConnection,
    reader: &BrowserRead,
    project: &str,
    hold: &wire::Authority,
    session: &str,
    sha256: &[u8; 32],
) -> Result<(), Error> {
    let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT FROM checklist.identity_browser_read_holds b
                JOIN checklist.storage_holds h ON h.id=b.hold_id
                JOIN checklist.transfer_grants g ON g.hold_id=b.hold_id
                CROSS JOIN LATERAL checklist.object_authority($1,$2,false,'browser_reader','media_read',false,g.id) a
                WHERE b.hold_id=$3 AND b.issuer_id=$1 AND b.project_id=$2 AND b.family_id=$4
                   AND h.details->>'gateway_session'=$5 AND g.id=$6 AND b.object_id=$7
                   AND b.object_version=$8 AND b.object_sha256=$9)",
        )
        .bind(reader.issuer_id()).bind(project).bind(&hold.hold_id).bind(reader.family_id())
        .bind(session_digest(session))
        .bind(hold.grant_id).bind(hold.object_id).bind(hold.object_version).bind(sha256.as_slice())
        .fetch_one(db).await?;
    if !allowed {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

fn projection(
    receipt: BrowserReceipt,
    resolved: Resolved,
    object: selection::BrowserObject,
    selector: Selector,
) -> Lease {
    let transfer = wire::Transfer {
        url: receipt.transfer.url.into(),
        headers: receipt
            .transfer
            .headers
            .iter()
            .map(|(name, value)| {
                (
                    name.to_string(),
                    value.to_str().expect("ASCII signed header").to_owned(),
                )
            })
            .collect(),
        expires_at: receipt.expires_at.clone(),
    };
    Lease {
        selector,
        object_id: object.id,
        grant_id: receipt.grant_id,
        object_version: object.version,
        size: resolved.size,
        representation: resolved.representation,
        content_type: resolved.content_type,
        sha256: object.sha256,
        offset: receipt.offset,
        length: receipt.length,
        eof: receipt.offset + receipt.length == resolved.size,
        chunk_sha256: receipt.chunk_sha256,
        format_prefix: receipt.format_prefix,
        hold_id: receipt.hold_id,
        expires_at: receipt.expires_at,
        transfer,
        release_secret: receipt.release_secret,
    }
}

fn session_digest(session: &str) -> String {
    Digest::hash(session.as_bytes()).to_string()
}

fn object_error(error: ObjectError) -> Error {
    match error {
        ObjectError::InvalidInput => Error::InvalidInput,
        ObjectError::Forbidden | ObjectError::ReferenceRequired => Error::Unauthorized,
        ObjectError::Missing | ObjectError::OriginalUnavailable(_) => Error::NotFound,
        ObjectError::TooLarge { .. } => Error::ResultTooLarge,
        ObjectError::Conflict => Error::Conflict,
        ObjectError::Store(error) => error.into(),
        _ => Error::Fenced,
    }
}

fn uuid(id: &str) -> Result<Uuid, Error> {
    Uuid::parse_str(id)
        .ok()
        .filter(|uuid| !uuid.is_nil() && uuid.to_string() == id)
        .ok_or(Error::InvalidInput)
}

fn check_hold(project: &str, hold: &str) -> Result<String, Error> {
    uuid(hold)?;
    browser_selector::decode(project).ok_or(Error::InvalidInput)
}
