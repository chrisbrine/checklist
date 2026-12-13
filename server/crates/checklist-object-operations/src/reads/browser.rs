use super::{Attachment, LOCK_PROJECT_ICON_REFERENCE, Read, Representation, initial_selection};
use crate::{
    backend::Locator,
    versions::{Error, hash_text, lock_ticket, removing},
};
use sqlx::PgConnection;
use uuid::Uuid;

pub struct BrowserObject {
    pub id: Uuid,
    pub version: i64,
    pub locator: Locator,
    pub size: u64,
    pub sha256: String,
    pub filename: String,
    pub content_type: String,
    pub attachment_id: Option<String>,
    pub hold_kind: &'static str,
}

pub async fn attachment(
    db: &mut PgConnection,
    (project, ticket, attachment_id): (&str, &str, &str),
    representation: Representation,
    (version, sha256): (i64, &str),
) -> Result<(BrowserObject, Representation), Error> {
    let attachment = super::attachment(db, project, attachment_id).await?;
    if attachment.task_id != ticket || attachment.unlinked || attachment.mode != "managed" {
        return Err(Error::Missing);
    }
    lock_ticket(db, project, Some(ticket)).await?;
    let (object, actual) =
        exact_attachment(db, &attachment, representation, (version, sha256)).await?;
    if object.digest != sha256 || removing(db, object.id).await? {
        return Err(Error::Missing);
    }
    let (filename, content_type): (String, String) = sqlx::query_as(
        "SELECT CASE WHEN $4 THEN o.display_name ELSE a.name END,
                CASE WHEN $4 THEN '' ELSE COALESCE(a.details->>'content_type','') END
         FROM checklist.objects o JOIN checklist.attachments a ON a.project_id=$1 AND a.id=$2
         WHERE o.id=$3",
    )
    .bind(project)
    .bind(attachment_id)
    .bind(object.id)
    .bind(actual == Representation::Preview)
    .fetch_one(db)
    .await?;
    Ok((
        BrowserObject {
            id: object.id,
            version: object.version,
            locator: object.locator,
            size: object.size,
            sha256: object.digest,
            filename,
            content_type,
            attachment_id: Some(attachment.id),
            hold_kind: "reader",
        },
        actual,
    ))
}

async fn exact_attachment(
    db: &mut PgConnection,
    attachment: &Attachment,
    representation: Representation,
    (version, sha256): (i64, &str),
) -> Result<(super::selection::Object, Representation), Error> {
    let mut read = Read {
        expected_revision: None,
        attachment_id: attachment.id.clone(),
        representation,
        object_version: Some(version),
        offset: None,
        length: None,
        stream_whole: false,
    };
    let (mut object, mut actual) = initial_selection(db, attachment, &read).await?;
    if actual == Representation::Preview && object.digest != sha256 {
        read.representation = Representation::Original;
        (object, actual) = initial_selection(db, attachment, &read).await?;
    }
    Ok((object, actual))
}

pub struct IconSelection<'a> {
    pub id: Uuid,
    pub version: i64,
    pub sha256: &'a [u8],
}

pub async fn icon(
    db: &mut PgConnection,
    project: &str,
    icon: IconSelection<'_>,
) -> Result<BrowserObject, Error> {
    let (bucket, key, size): (String, String, i64) = sqlx::query_as(
        "SELECT bucket,object_key,size::bigint FROM checklist.objects
         WHERE id=$1 AND project_id=$2 AND object_version=$3 AND sha256=$4
           AND ticket_id IS NULL AND kind='project_icon' AND state='available'
           AND bucket_role='managed' AND provider_version IS NULL AND size>0 FOR SHARE",
    )
    .bind(icon.id)
    .bind(project)
    .bind(icon.version)
    .bind(icon.sha256)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Missing)?;
    if removing(db, icon.id).await? {
        return Err(Error::Missing);
    }
    sqlx::query_scalar::<_, i32>(LOCK_PROJECT_ICON_REFERENCE)
        .bind(project)
        .bind(icon.id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Missing)?;
    Ok(BrowserObject {
        id: icon.id,
        version: icon.version,
        sha256: hash_text(icon.sha256),
        size: size as u64,
        locator: Locator::new(&bucket, &key)?,
        filename: "icon.png".to_owned(),
        content_type: "image/png".to_owned(),
        attachment_id: None,
        hold_kind: "project_icon_reader",
    })
}
