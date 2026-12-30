use super::Upload;
use crate::{
    backend::{Locator, ObjectProof},
    versions::{Authority, Error, Issuer, hash_text, timestamp},
};
use sqlx::{FromRow, PgConnection, postgres::PgRow};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(FromRow)]
struct PendingRow {
    bucket: String,
    object_id: Uuid,
    principal: String,
    object_series_id: Uuid,
    version: i64,
    ticket: Option<String>,
    ticket_revision: Option<i64>,
    previous_object_id: Option<Uuid>,
    commit_command_id: Option<Uuid>,
    staging_key: String,
    object_key: String,
    size: i64,
    sha256: Vec<u8>,
    expires_at: OffsetDateTime,
    expired: bool,
    state: String,
    kind: String,
    display_name: String,
}

pub struct Pending {
    pub object: Uuid,
    pub(super) principal: String,
    pub series: Uuid,
    pub(super) version: i64,
    pub ticket: Option<String>,
    pub(super) ticket_revision: Option<i64>,
    pub(super) previous: Option<Uuid>,
    pub command: Option<Uuid>,
    pub staging: Locator,
    pub final_key: Locator,
    pub proof: ObjectProof,
    pub(super) expires: OffsetDateTime,
    pub expired: bool,
    pub state: String,
    pub kind: String,
    pub(super) name: String,
}

impl Pending {
    pub fn from_row(row: PgRow) -> Result<Self, Error> {
        let r = PendingRow::from_row(&row)?;
        Ok(Self {
            object: r.object_id,
            principal: r.principal,
            series: r.object_series_id,
            version: r.version,
            ticket: r.ticket,
            ticket_revision: r.ticket_revision,
            previous: r.previous_object_id,
            command: r.commit_command_id,
            staging: Locator::new(&r.bucket, &r.staging_key)?,
            final_key: Locator::new(&r.bucket, &r.object_key)?,
            proof: ObjectProof {
                bytes: r.size as u64,
                sha256: r.sha256.try_into().map_err(|_| Error::SourceChanged)?,
            },
            expires: r.expires_at,
            expired: r.expired,
            state: r.state,
            kind: r.kind,
            name: r.display_name,
        })
    }

    pub(super) fn receipt(&self, upload: Uuid) -> Upload {
        Upload {
            upload_id: upload,
            object_id: self.object,
            object_series_id: self.series,
            object_version: self.version,
            size: self.proof.bytes,
            sha256: hash_text(&self.proof.sha256),
            expires_at: timestamp(self.expires),
            state: self.state.clone(),
        }
    }
}

pub(super) async fn load(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    upload: Uuid,
    current: &Authority,
) -> Result<Option<Pending>, Error> {
    let row = sqlx::query(include_str!("load_pending.sql"))
        .bind(upload)
        .bind(project)
        .bind(issuer.id)
        .bind(&current.principal)
        .bind(current.issuer_generation)
        .bind(current.grant_generation)
        .bind(current.epoch)
        .bind(current.incarnation)
        .bind(issuer.capability)
        .fetch_optional(db)
        .await?;
    row.map(Pending::from_row).transpose()
}
