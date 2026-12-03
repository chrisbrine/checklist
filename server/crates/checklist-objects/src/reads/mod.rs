//! Exact managed attachment reads and hold admission.

use crate::{
    backend::{Locator, ReadRange, SignedTransfer, Transfer},
    versions::{
        Authority, Error, GRANT_SECONDS, Grant, HOLD_SECONDS, Issuer, MAX_OBJECT_BYTES,
        MAX_RANGE_BYTES, Objects, hash_text, lock_ticket, removing, timestamp,
    },
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Row};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Representation {
    #[default]
    Metadata,
    Original,
    Preview,
}

impl Representation {
    fn name(self) -> &'static str {
        match self {
            Self::Metadata => "metadata",
            Self::Original => "original",
            Self::Preview => "preview",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Read {
    pub attachment_id: String,
    #[serde(default)]
    pub representation: Representation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_version: Option<i64>,
    pub offset: Option<u64>,
    pub length: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Attachment {
    pub id: String,
    pub project_id: String,
    pub task_id: String,
    pub artifact_id: Option<String>,
    pub revision: i64,
    pub name: String,
    pub mode: String,
    pub availability: String,
    pub size: Option<u64>,
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub keep_original: bool,
    pub unlinked: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Lease {
    pub attachment: Attachment,
    #[serde(default)]
    pub representation: Representation,
    pub object_id: Uuid,
    pub object_version: i64,
    pub sha256: String,
    pub size: u64,
    pub offset: u64,
    pub length: u64,
    pub next_offset: u64,
    pub eof: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_sha256: Option<String>,
    pub read_hold_id: String,
    pub read_hold_expires_at: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Basis {
    incarnation: Uuid,
    epoch: i64,
    issuer: String,
    issuer_generation: i64,
    grant_generation: i64,
    capability: String,
    range: Option<(u64, u64)>,
    #[serde(default)]
    exact_version: bool,
    closed: bool,
}

impl Basis {
    fn new(
        authority: &Authority,
        issuer: &Issuer<'_>,
        range: Option<ReadRange>,
        exact_version: bool,
    ) -> Self {
        Self {
            incarnation: authority.incarnation,
            epoch: authority.epoch,
            issuer: issuer.id.to_owned(),
            issuer_generation: authority.issuer_generation,
            grant_generation: authority.grant_generation,
            capability: issuer.capability.to_owned(),
            range: range.map(|range| (range.start(), range.end())),
            exact_version,
            closed: false,
        }
    }

    fn matches(&self, authority: &Authority, issuer: &Issuer<'_>) -> bool {
        self.incarnation == authority.incarnation
            && self.epoch == authority.epoch
            && self.issuer == issuer.id
            && self.issuer_generation == authority.issuer_generation
            && self.grant_generation == authority.grant_generation
            && self.capability == issuer.capability
    }
}

struct Object {
    id: Uuid,
    version: i64,
    locator: Locator,
    size: u64,
    digest: String,
}

impl Objects {
    pub async fn attachment(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        id: &str,
    ) -> Result<(Attachment, String), Error> {
        let authority = issuer.lock(db, project).await?;
        let server: Uuid =
            sqlx::query_scalar("SELECT server_id FROM checklist.installation WHERE singleton")
                .fetch_one(&mut *db)
                .await?;
        let data = attachment(db, project, id).await?;
        let basis = serde_json::to_vec(&(
            server,
            authority.incarnation,
            authority.epoch,
            issuer.id,
            authority.issuer_generation,
            authority.grant_generation,
            "attachment_read_metadata",
            &data,
        ))
        .expect("serializable metadata tag");
        let digest = ring::digest::digest(&ring::digest::SHA256, &basis);
        let etag = format!("\"{}-{}\"", data.revision, hash_text(digest.as_ref()));
        Ok((data, etag))
    }

    pub async fn lease(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        args: &Read,
    ) -> Result<Lease, Error> {
        if args.representation == Representation::Metadata
            || (args.offset.is_some() != args.length.is_some())
            || (args.offset.is_some() && args.representation != Representation::Original)
            || args.object_version.is_some_and(|version| version <= 0)
        {
            return Err(Error::InvalidInput);
        }
        let authority = issuer.lock(db, project).await?;
        let attachment = attachment(db, project, &args.attachment_id).await?;
        lock_ticket(db, project, Some(&attachment.task_id)).await?;
        if attachment.unlinked || attachment.mode != "managed" {
            return Err(Error::OriginalUnavailable(attachment.availability));
        }
        let preview = if args.representation == Representation::Preview {
            selected(
                db,
                &attachment,
                Representation::Preview,
                args.object_version,
            )
            .await?
        } else {
            None
        };
        let (object, representation) = match preview {
            Some(object) => (object, Representation::Preview),
            None if args.object_version.is_none() && attachment.availability != "available" => {
                return Err(Error::OriginalUnavailable(attachment.availability));
            }
            None => (
                selected(
                    db,
                    &attachment,
                    Representation::Original,
                    args.object_version,
                )
                .await?
                .ok_or_else(|| Error::OriginalUnavailable(attachment.availability.clone()))?,
                Representation::Original,
            ),
        };
        if removing(db, object.id).await? {
            return Err(Error::OriginalUnavailable(attachment.availability));
        }
        let (offset, length, range) =
            range(issuer.owner, object.size, args.offset.zip(args.length))?;
        if length > 0 || issuer.owner {
            self.require_signer()?;
        }

        let id = Uuid::new_v4().to_string();
        let details = serde_json::to_value(Basis::new(
            &authority,
            issuer,
            range,
            args.object_version.is_some(),
        ))
        .expect("serializable basis");
        let expires: OffsetDateTime = sqlx::query_scalar(
            "INSERT INTO checklist.storage_holds
             (id,project_id,object_id,attachment_id,revision,owner_reference_id,kind,state,expires_at,details)
             VALUES ($1,$2,$3,$4,1,$5,'reader','active',clock_timestamp()+make_interval(secs=>$6),$7)
             RETURNING expires_at",
        ).bind(&id).bind(project).bind(object.id).bind(&attachment.id).bind(&authority.principal)
        .bind(HOLD_SECONDS as f64).bind(details).fetch_one(db).await?;
        Ok(Lease {
            attachment,
            representation,
            object_id: object.id,
            object_version: object.version,
            sha256: object.digest.clone(),
            size: object.size,
            offset,
            length,
            next_offset: offset + length,
            eof: offset + length == object.size,
            chunk_sha256: (length == object.size).then_some(object.digest),
            read_hold_id: id,
            read_hold_expires_at: timestamp(expires),
        })
    }

    /// Recover the label of a lease saved before representations were returned.
    /// The historical reference identifies the bytes even if the head moved.
    pub async fn label_legacy_lease(
        &self,
        db: &mut PgConnection,
        project: &str,
        requested: Representation,
        lease: &mut Lease,
    ) -> Result<(), Error> {
        if lease.representation != Representation::Metadata {
            return Ok(());
        }
        let representations: Vec<String> = sqlx::query_scalar(
            "SELECT r.representation FROM checklist.object_references r
             JOIN checklist.objects o ON o.id=r.object_id
             WHERE r.project_id=$1 AND r.ticket_id=$2 AND r.ref_kind='attachment' AND r.ref_id=$3
               AND r.object_id=$4 AND o.object_version=$5
               AND (r.representation='original' OR (r.representation='preview' AND $6='preview'))
             LIMIT 2",
        )
        .bind(project)
        .bind(&lease.attachment.task_id)
        .bind(&lease.attachment.id)
        .bind(lease.object_id)
        .bind(lease.object_version)
        .bind(requested.name())
        .fetch_all(db)
        .await?;
        lease.representation = match representations.as_slice() {
            [representation] if representation == "original" => Representation::Original,
            [representation] if representation == "preview" => Representation::Preview,
            _ => return Err(Error::OriginalUnavailable("reference_removed".into())),
        };
        Ok(())
    }

    /// Mint only the leased range and version. Calls after release, expiry
    /// or loss of the retained attachment link keep the safe lease receipt.
    pub async fn read_handle(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        lease: &Lease,
    ) -> Result<Option<(SignedTransfer, String)>, Error> {
        let authority = issuer.lock(db, project).await?;
        match lock_ticket(db, project, Some(&lease.attachment.task_id)).await {
            Err(Error::Missing) => return Ok(None),
            result => {
                result?;
            }
        }
        let Some((object, active_link)) = exact(db, project, lease).await? else {
            return Ok(None);
        };
        if removing(db, object.id).await? {
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT expires_at,details::jsonb FROM checklist.storage_holds
             WHERE project_id=$1 AND id=$2 AND kind='reader' AND state='active'
               AND object_id=$3 AND owner_reference_id=$4 AND attachment_id=$5 AND expires_at>clock_timestamp()
             FOR SHARE",
        ).bind(project).bind(&lease.read_hold_id).bind(lease.object_id).bind(&authority.principal)
        .bind(&lease.attachment.id).fetch_optional(&mut *db).await?;
        let Some(row) = row else { return Ok(None) };
        let basis: Basis =
            serde_json::from_value(row.try_get("details")?).map_err(|_| Error::Conflict)?;
        if basis.closed
            || !basis.matches(&authority, issuer)
            || !(active_link || basis.exact_version)
        {
            return Ok(None);
        }
        let range = basis
            .range
            .map(|(start, end)| ReadRange::new(start, end))
            .transpose()?;
        let bytes = range.map_or(object.size, |range| range.end() - range.start() + 1);
        if (bytes == 0 && !issuer.owner)
            || lease.length != bytes
            || lease.offset != range.map_or(0, ReadRange::start)
            || lease.sha256 != object.digest
        {
            return Ok(None);
        }
        let hold_expiry: OffsetDateTime = row.try_get("expires_at")?;
        self.sign(
            db,
            Grant {
                issuer,
                authority: &authority,
                object: object.id,
                hold: Some(&lease.read_hold_id),
                upload: None,
                locator: object.locator,
                transfer: Transfer::Get { range },
                bytes,
                latest: hold_expiry - time::Duration::seconds(HOLD_SECONDS - GRANT_SECONDS),
            },
        )
        .await
    }

    /// Close admission now. Maintain cleanup protection while any admitted
    /// transfer lacks proof of both endings and has time left.
    pub async fn release_reader(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        id: &str,
    ) -> Result<&'static str, Error> {
        let authority = issuer.lock(db, project).await?;
        let row = sqlx::query(
            "SELECT h.object_id,h.owner_reference_id::text AS holder,h.state
             FROM checklist.storage_holds h WHERE h.project_id=$1 AND h.id=$2 AND h.kind='reader'",
        )
        .bind(project)
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Missing)?;
        if !issuer.owner
            && row.try_get::<Option<String>, _>("holder")?.as_deref() != Some(&authority.principal)
        {
            return Err(Error::Forbidden);
        }
        if row.try_get::<&str, _>("state")? == "released" {
            return Ok("released");
        }
        if let Some(object) = row.try_get::<Option<Uuid>, _>("object_id")? {
            sqlx::query("SELECT 1 FROM checklist.objects WHERE id=$1 FOR UPDATE")
                .bind(object)
                .execute(&mut *db)
                .await?;
        }
        sqlx::query("SELECT 1 FROM checklist.storage_holds WHERE id=$1 FOR UPDATE")
            .bind(id)
            .execute(&mut *db)
            .await?;
        sqlx::query(
            "UPDATE checklist.transfer_grants SET expires_at=created_at+interval '1 microsecond'
             WHERE hold_id=$1 AND expires_at > created_at+interval '1 microsecond'",
        )
        .bind(id)
        .execute(&mut *db)
        .await?;
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.transfer_admissions a
             JOIN checklist.transfer_grants g ON g.id=a.grant_id
             WHERE g.hold_id=$1 AND a.finished_at IS NULL AND a.deadline>clock_timestamp())",
        )
        .bind(id)
        .fetch_one(&mut *db)
        .await?;
        let state = if active { "active" } else { "released" };
        sqlx::query(
            "UPDATE checklist.storage_holds SET state=$2,revision=revision+1,
               details=jsonb_set(details,'{closed}','true')
             WHERE id=$1 AND (state IS DISTINCT FROM $2 OR details->>'closed' IS DISTINCT FROM 'true')",
        ).bind(id).bind(state).execute(db).await?;
        Ok(state)
    }
}

async fn attachment(db: &mut PgConnection, project: &str, id: &str) -> Result<Attachment, Error> {
    let row = sqlx::query(
        "SELECT a.id::text,a.task_id::text,a.artifact_id::text,a.revision::bigint,a.name,a.mode,
                a.availability,a.size::bigint,encode(a.sha256,'hex') AS sha256,a.keep_original,a.unlinked,
                a.details->>'description' AS description,a.details->>'author' AS author,a.details->>'origin' AS origin
         FROM checklist.attachments a LEFT JOIN checklist.tickets t
           ON t.project_id=a.project_id AND t.id=a.task_id
         WHERE a.project_id=$1 AND a.id=$2 AND (a.task_id IS NULL OR (NOT t.purged AND NOT t.trashed))",
    ).bind(project).bind(id).fetch_optional(db).await?.ok_or(Error::Missing)?;
    let task_id = row
        .try_get::<Option<String>, _>("task_id")?
        .ok_or(Error::ReferenceRequired)?;
    Ok(Attachment {
        id: row.try_get("id")?,
        project_id: project.to_owned(),
        task_id,
        artifact_id: row.try_get("artifact_id")?,
        revision: row.try_get("revision")?,
        name: row.try_get("name")?,
        mode: row.try_get("mode")?,
        availability: row.try_get("availability")?,
        size: row
            .try_get::<Option<i64>, _>("size")?
            .map(|size| size as u64),
        sha256: row.try_get("sha256")?,
        description: row.try_get("description")?,
        author: row.try_get("author")?,
        origin: row.try_get("origin")?,
        keep_original: row.try_get("keep_original")?,
        unlinked: row.try_get("unlinked")?,
    })
}

async fn selected(
    db: &mut PgConnection,
    attachment: &Attachment,
    representation: Representation,
    version: Option<i64>,
) -> Result<Option<Object>, Error> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT r.object_id FROM checklist.object_references r
         JOIN checklist.objects o ON o.id=r.object_id
         WHERE r.project_id=$1 AND r.ticket_id=$2 AND r.ref_kind='attachment' AND r.ref_id=$3
           AND r.representation=$4
           AND (CASE WHEN $5::bigint IS NULL THEN r.active ELSE o.object_version=$5 END)
         LIMIT 2",
    )
    .bind(&attachment.project_id)
    .bind(&attachment.task_id)
    .bind(&attachment.id)
    .bind(representation.name())
    .bind(version)
    .fetch_all(&mut *db)
    .await?;
    let id = match ids.as_slice() {
        [id] => *id,
        [] => return Ok(None),
        _ => return Err(Error::Conflict),
    };
    // A present but unavailable preview never silently serves different bytes.
    let Some(object) = lock_object(db, &attachment.project_id, &attachment.task_id, id).await?
    else {
        return Err(Error::OriginalUnavailable(attachment.availability.clone()));
    };
    if visible_link(
        db,
        &attachment.project_id,
        &attachment.task_id,
        &attachment.id,
        id,
        representation,
        version.is_some(),
    )
    .await?
    .is_none()
    {
        return Err(Error::Conflict);
    }
    Ok(Some(object))
}

async fn exact(
    db: &mut PgConnection,
    project: &str,
    lease: &Lease,
) -> Result<Option<(Object, bool)>, Error> {
    let Some(object) = lock_object(db, project, &lease.attachment.task_id, lease.object_id).await?
    else {
        return Ok(None);
    };
    if object.version != lease.object_version {
        return Ok(None);
    }
    let link = visible_link(
        db,
        project,
        &lease.attachment.task_id,
        &lease.attachment.id,
        lease.object_id,
        lease.representation,
        true,
    )
    .await?;
    Ok(link.map(|active| (object, active)))
}

async fn visible_link(
    db: &mut PgConnection,
    project: &str,
    ticket: &str,
    attachment: &str,
    object: Uuid,
    representation: Representation,
    historical: bool,
) -> Result<Option<bool>, Error> {
    let active = sqlx::query_scalar(
        "SELECT r.active FROM checklist.object_references r
         JOIN checklist.attachments a ON a.project_id=r.project_id AND a.id=r.ref_id AND a.task_id=r.ticket_id
         WHERE r.project_id=$1 AND r.ticket_id=$2 AND r.ref_kind='attachment' AND r.ref_id=$3
           AND r.object_id=$4 AND NOT a.unlinked AND a.mode='managed' AND r.representation=$5
           AND (CASE WHEN r.active THEN r.representation='preview' OR a.availability='available' ELSE $6 END)
         FOR SHARE OF a,r",
    ).bind(project).bind(ticket).bind(attachment).bind(object).bind(representation.name())
        .bind(historical).fetch_optional(db).await?;
    Ok(active)
}

async fn lock_object(
    db: &mut PgConnection,
    project: &str,
    ticket: &str,
    id: Uuid,
) -> Result<Option<Object>, Error> {
    let row = sqlx::query(
        "SELECT object_version::bigint,bucket,object_key,size::bigint,sha256::bytea
         FROM checklist.objects WHERE id=$1 AND project_id=$2 AND ticket_id=$3
           AND state='available' AND bucket_role='managed' AND provider_version IS NULL FOR SHARE",
    )
    .bind(id)
    .bind(project)
    .bind(ticket)
    .fetch_optional(db)
    .await?;
    row.map(|row| {
        Ok(Object {
            id,
            version: row.try_get("object_version")?,
            locator: Locator::new(row.try_get("bucket")?, row.try_get("object_key")?)?,
            size: row.try_get::<i64, _>("size")? as u64,
            digest: hash_text(row.try_get::<&[u8], _>("sha256")?),
        })
    })
    .transpose()
}

fn range(
    owner: bool,
    size: u64,
    requested: Option<(u64, u64)>,
) -> Result<(u64, u64, Option<ReadRange>), Error> {
    let Some((offset, length)) = requested else {
        let limit = if owner {
            MAX_OBJECT_BYTES
        } else {
            MAX_RANGE_BYTES
        };
        if size > limit {
            return Err(Error::TooLarge { size, limit });
        }
        let range = if owner || size == 0 {
            None
        } else {
            Some(ReadRange::new(0, size - 1)?)
        };
        return Ok((0, size, range));
    };
    if !(1..=MAX_RANGE_BYTES).contains(&length) || (offset >= size && (offset != 0 || size != 0)) {
        return Err(Error::InvalidInput);
    }
    let length = length.min(size - offset);
    let range = if length == 0 {
        None
    } else {
        Some(ReadRange::new(offset, offset + length - 1)?)
    };
    Ok((offset, length, range))
}
