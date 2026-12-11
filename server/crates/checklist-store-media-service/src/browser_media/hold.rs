use super::release;
use checklist_domain::{browser_media::MAX_WHOLE, identity::encode_secret};
use checklist_object_operations::{
    backend::{BrowserParent, BrowserScope, ReadRange, SignedTransfer, Transfer},
    reads::browser::BrowserObject,
    versions::{Authority, Error, Grant, Issuer, MAX_RANGE_BYTES, Objects, hash_bytes},
};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

const ADMISSION_SECONDS: i64 = 30;
const RETENTION_SECONDS: i64 = ADMISSION_SECONDS + 15 * 60 + 2;

pub(super) struct BrowserIssuer<'a> {
    pub id: &'a str,
    pub family_id: Uuid,
    pub authority: Authority,
    pub server_id: Uuid,
    pub session_digest: String,
}

pub(super) struct BrowserGrant<'a> {
    pub project: &'a str,
    pub parent: BrowserParent,
    pub object: &'a BrowserObject,
    pub range: Option<(u64, u64)>,
    pub format_bytes: usize,
}

pub(super) struct BrowserReceipt {
    pub grant_id: Uuid,
    pub hold_id: String,
    pub release_secret: String,
    pub offset: u64,
    pub length: u64,
    pub chunk_sha256: Option<String>,
    pub format_prefix: Option<Vec<u8>>,
    pub transfer: SignedTransfer,
    pub expires_at: String,
}

pub(super) async fn browser_read(
    objects: &Objects,
    db: &mut PgConnection,
    issuer: &BrowserIssuer<'_>,
    grant: BrowserGrant<'_>,
) -> Result<BrowserReceipt, Error> {
    objects.require_signer()?;
    let object = grant.object;
    let (range, bytes) = exact_range(object.size, grant.range)?;
    let (chunk_sha256, format_prefix) =
        browser_range_proof(objects, object, range, grant.format_bytes).await?;
    let id = Uuid::new_v4().to_string();
    let mut secret = [0; 32];
    SystemRandom::new()
        .fill(&mut secret)
        .map_err(|_| Error::Unavailable)?;
    let scope = BrowserScope {
        issuer_id: issuer.id.to_owned(),
        family_id: issuer.family_id,
        project_id: grant.project.to_owned(),
        grant_generation: issuer.authority.grant_generation,
        object_id: object.id,
        object_version: object.version,
        object_sha256: object.sha256.clone(),
        hold_id: id.clone(),
        parent_capability: grant.parent,
    };
    let deadline = reserve(db, issuer, object, &scope, &secret).await?;
    let draft = Grant {
        issuer: &Issuer {
            id: issuer.id,
            owner: false,
            capability: "media_read",
            write: false,
        },
        authority: &issuer.authority,
        object: object.id,
        hold: Some(&id),
        upload: None,
        locator: object.locator.clone(),
        transfer: Transfer::Get { range },
        bytes,
        latest: deadline - Duration::seconds(RETENTION_SECONDS - ADMISSION_SECONDS),
    };
    let (grant_id, transfer, expires_at) = objects
        .sign_bound(db, draft, Some(scope))
        .await?
        .ok_or(Error::Unavailable)?;
    Ok(BrowserReceipt {
        grant_id,
        hold_id: id,
        release_secret: encode_secret(&secret),
        offset: range.map_or(0, ReadRange::start),
        length: bytes,
        chunk_sha256,
        format_prefix,
        transfer,
        expires_at,
    })
}

async fn browser_range_proof(
    objects: &Objects,
    object: &BrowserObject,
    range: Option<ReadRange>,
    max_prefix: usize,
) -> Result<(Option<String>, Option<Vec<u8>>), Error> {
    let Some(range) = range else {
        return Ok((None, None));
    };
    let digest = if range.start() == 0 && range.end() + 1 == object.size {
        object.sha256.clone()
    } else {
        objects
            .maintenance()
            .range_sha256(&object.locator, range, object.size)
            .await?
    };
    let prefix = if range.start() > 0 || range.end() + 1 < max_prefix as u64 {
        Some(
            objects
                .maintenance()
                .read_prefix(&object.locator, object.size, max_prefix)
                .await?,
        )
    } else {
        None
    };
    Ok((Some(digest), prefix))
}

fn exact_range(size: u64, range: Option<(u64, u64)>) -> Result<(Option<ReadRange>, u64), Error> {
    let Some((start, length)) = range else {
        if size > MAX_WHOLE {
            return Err(Error::TooLarge {
                size,
                limit: MAX_WHOLE,
            });
        }
        return Ok((None, size));
    };
    let end = start
        .checked_add(length)
        .filter(|&end| end <= size)
        .ok_or(Error::InvalidInput)?;
    if !(1..=MAX_RANGE_BYTES).contains(&length) {
        return Err(Error::InvalidInput);
    }
    Ok((Some(ReadRange::new(start, end - 1)?), length))
}

async fn reserve(
    db: &mut PgConnection,
    issuer: &BrowserIssuer<'_>,
    object: &BrowserObject,
    scope: &BrowserScope,
    secret: &[u8; 32],
) -> Result<OffsetDateTime, Error> {
    let details = serde_json::json!({
        "object_version": object.version, "sha256": object.sha256,
        "gateway_session": issuer.session_digest,
    });
    let deadline: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO checklist.storage_holds
         (id,project_id,object_id,attachment_id,revision,owner_reference_id,kind,state,expires_at,details)
         VALUES ($1,$2,$3,$4,1,$5,$6,'active',clock_timestamp()+make_interval(secs=>$7),$8)
         RETURNING expires_at",
    )
    .bind(&scope.hold_id).bind(&scope.project_id).bind(object.id).bind(&object.attachment_id)
    .bind(&issuer.authority.principal).bind(object.hold_kind).bind(RETENTION_SECONDS as f64)
    .bind(details).fetch_one(&mut *db).await?;
    let input = release::Binding {
        issuer: issuer.id,
        project: &scope.project_id,
        hold: &scope.hold_id,
        server_id: issuer.server_id,
        incarnation: issuer.authority.incarnation,
    };
    let verifier = hmac::sign(&release::key(secret), &input.message());
    sqlx::query(
        "INSERT INTO checklist.identity_browser_read_holds
         (hold_id,issuer_id,family_id,project_id,grant_generation,object_id,object_version,
          object_sha256,parent_capability,delivery_deadline,release_verifier)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
    )
    .bind(&scope.hold_id)
    .bind(issuer.id)
    .bind(issuer.family_id)
    .bind(&scope.project_id)
    .bind(scope.grant_generation)
    .bind(object.id)
    .bind(object.version)
    .bind(hash_bytes(&object.sha256)?.as_slice())
    .bind(scope.parent_capability.as_str())
    .bind(deadline)
    .bind(verifier.as_ref())
    .execute(db)
    .await?;
    Ok(deadline)
}
