use crate::versions::Error;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection, Row};

#[derive(Clone, Debug, Deserialize, FromRow, Serialize)]
pub struct Attachment {
    pub id: String,
    pub project_id: String,
    pub task_id: String,
    artifact_id: Option<String>,
    pub revision: i64,
    pub name: String,
    pub mode: String,
    pub availability: String,
    #[sqlx(skip)]
    pub size: Option<u64>,
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub(super) keep_original: bool,
    pub(super) unlinked: bool,
}

impl Attachment {
    pub fn verify_revision(&self, expected: Option<i64>) -> Result<(), Error> {
        match expected {
            Some(revision) if revision < 0 => Err(Error::InvalidInput),
            Some(revision) if revision != self.revision => Err(Error::Conflict),
            _ => Ok(()),
        }
    }
}

pub(super) async fn attachment(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<Attachment, Error> {
    let row = sqlx::query(
        "SELECT a.id::text,a.project_id::text,COALESCE(a.task_id::text,'') AS task_id,
                a.artifact_id::text,a.revision::bigint,a.name,a.mode,
                a.availability,a.size::bigint,encode(a.sha256,'hex') AS sha256,a.keep_original,a.unlinked,
                a.details->>'description' AS description,a.details->>'author' AS author,a.details->>'origin' AS origin
         FROM checklist.attachments a LEFT JOIN checklist.tickets t
           ON t.project_id=a.project_id AND t.id=a.task_id
         WHERE a.project_id=$1 AND a.id=$2 AND (a.task_id IS NULL OR (NOT t.purged AND NOT t.trashed))",
    ).bind(project).bind(id).fetch_optional(db).await?.ok_or(Error::Missing)?;
    let mut item = Attachment::from_row(&row)?;
    if item.task_id.is_empty() {
        return Err(Error::ReferenceRequired);
    }
    item.size = row
        .try_get::<Option<i64>, _>("size")?
        .map(|size| size as u64);
    Ok(item)
}

#[cfg(feature = "difftest-fixture")]
impl super::Read {
    pub fn original(attachment_id: String) -> Self {
        Self {
            attachment_id,
            representation: super::Representation::Original,
            ..Self::default()
        }
    }
}
