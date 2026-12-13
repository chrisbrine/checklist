use super::{Attachment, Lease, Read, Representation};
use crate::{
    backend::{Locator, ReadRange},
    versions::{Error, Kind, MAX_OBJECT_BYTES, MAX_RANGE_BYTES, hash_text},
};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

pub(super) struct Object {
    pub(super) id: Uuid,
    pub(super) version: i64,
    pub(super) locator: Locator,
    pub(super) size: u64,
    pub(super) limit: u64,
    pub(super) digest: String,
}

pub(super) async fn initial_selection(
    db: &mut PgConnection,
    attachment: &Attachment,
    args: &Read,
) -> Result<(Object, Representation), Error> {
    let preview = if args.representation == Representation::Preview {
        selected(db, attachment, Representation::Preview, args.object_version).await?
    } else {
        None
    };
    let (object, representation) = match preview {
        Some(object) => (object, Representation::Preview),
        None if args.object_version.is_none() && attachment.availability != "available" => {
            return Err(Error::OriginalUnavailable(attachment.availability.clone()));
        }
        None => (
            selected(
                db,
                attachment,
                Representation::Original,
                args.object_version,
            )
            .await?
            .ok_or_else(|| Error::OriginalUnavailable(attachment.availability.clone()))?,
            Representation::Original,
        ),
    };
    Ok((object, representation))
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
        attachment,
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

pub(super) async fn exact(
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
        &lease.attachment,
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
    attachment: &Attachment,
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
    ).bind(project).bind(&attachment.task_id).bind(&attachment.id).bind(object).bind(representation.name())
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
        "SELECT object_version::bigint,bucket,object_key,size::bigint,sha256::bytea,kind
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
            limit: serde_json::from_value(row.try_get::<String, _>("kind")?.into())
                .map_or(MAX_OBJECT_BYTES, Kind::max_bytes),
            digest: hash_text(row.try_get::<&[u8], _>("sha256")?),
        })
    })
    .transpose()
}

pub(super) async fn fenced_attachment(
    db: &mut PgConnection,
    project: &str,
    issuer: &crate::versions::Issuer<'_>,
    args: &Read,
) -> Result<(crate::versions::Authority, Attachment), Error> {
    if args.representation == Representation::Metadata
        || (args.offset.is_some() != args.length.is_some())
        || args.object_version.is_some_and(|version| version <= 0)
    {
        return Err(Error::InvalidInput);
    }
    let authority = issuer.lock(db, project).await?;
    let mut attachment = super::attachment(db, project, &args.attachment_id).await?;
    crate::versions::lock_ticket(db, project, Some(&attachment.task_id)).await?;
    if args.expected_revision.is_some() {
        attachment = super::attachment(db, project, &args.attachment_id).await?;
        attachment.verify_revision(args.expected_revision)?;
    }
    Ok((authority, attachment))
}

/// Why a lease whose range no longer matches its object gets no transfer.
pub(super) fn unleased_reason(lease: &Lease) -> &'static str {
    match lease.length {
        0 => "empty_range",
        _ => "range_changed",
    }
}

pub(super) fn leased_bytes(
    owner: bool,
    range: Option<ReadRange>,
    object: &Object,
    lease: &Lease,
) -> Option<u64> {
    let bytes = range.map_or(object.size, |r| r.end() - r.start() + 1);
    let ok = (bytes > 0 || owner)
        && lease.length == bytes
        && lease.offset == range.map_or(0, ReadRange::start)
        && lease.sha256 == object.digest;
    ok.then_some(bytes)
}

pub(super) fn range(
    owner_limit: Option<u64>,
    size: u64,
    requested: Option<(u64, u64)>,
) -> Result<(u64, u64, Option<ReadRange>), Error> {
    let Some((offset, length)) = requested else {
        let limit = owner_limit.unwrap_or(MAX_RANGE_BYTES);
        if size > limit {
            return Err(Error::TooLarge { size, limit });
        }
        let range = if owner_limit.is_some() || size == 0 {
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
