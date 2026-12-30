use super::{
    Error, ExportRequest, FORMAT, MAX_PART_BYTES, MAX_PARTS, MAX_ROWS, PortablePart, PortableTicket,
};
use sqlx::PgConnection;
use std::{
    fs::{File, OpenOptions, symlink_metadata},
    io::{BufRead, BufReader, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use uuid::Uuid;

/// Seal a prebuilt projection in the operator channel. The owner routes can
/// observe availability, but cannot register or read its private source.
pub async fn register_projection(
    db: &mut PgConnection,
    project: &str,
    source: &super::super::StagedRecovery,
    projection: impl IntoIterator<Item = Result<PortablePart, Error>>,
) -> Result<String, Error> {
    seal_projection(
        db,
        project,
        source.generation(),
        source.manifest_sha256(),
        projection,
    )
    .await
}

/// The separate local operator supplies the digest of its verified snapshot.
/// Bind it to the exact published recovery object and bounded typed spool.
pub async fn seal_projection(
    db: &mut PgConnection,
    project: &str,
    backup: Uuid,
    source_manifest: [u8; 32],
    projection: impl IntoIterator<Item = Result<PortablePart, Error>>,
) -> Result<String, Error> {
    let mut basis = ProjectionDigest::new();
    for part in projection {
        basis.add(project, &part?)?;
    }
    let digest = crate::versions::hash_text(&basis.finish()?);
    let generation = backup.to_string();
    let count=sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,project_id,family,revision,subject_id,state,created_at,details)
         SELECT $1,$2,'portable_projection',1,$3,'verified',clock_timestamp(),
                jsonb_build_object('format_version',1,'source_sha256',encode(g.manifest_sha256,'hex'),
                                   'projection_sha256',$5::text)
         FROM checklist.backup_generations g JOIN checklist.backup_capture_barriers b ON b.backup_id=g.id
         JOIN checklist.objects m ON m.id=g.manifest_object
         WHERE g.id=$3 AND g.state='complete' AND g.verified_at IS NOT NULL
           AND g.manifest_sha256=$4 AND m.sha256=$4 AND m.state='available'
           AND m.bucket_role='operator_recovery' AND b.state='published'
           AND b.capture_metadata->'projects' ? $2 FOR SHARE OF g,b,m
         ON CONFLICT(id) DO NOTHING",
    ).bind(projection_id(&generation,project)).bind(project).bind(&generation)
        .bind(source_manifest.as_slice()).bind(&digest).execute(&mut *db).await?.rows_affected();
    if count == 1 {
        return Ok(digest);
    }
    let exact = projection_available(
        db,
        project,
        &ExportRequest {
            backup_id: backup,
            format_version: FORMAT,
        },
    )
    .await?;
    let source_matches: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.backup_generations WHERE id=$1 AND manifest_sha256=$2)",
    ).bind(generation).bind(source_manifest.as_slice()).fetch_one(db).await?;
    if source_matches && exact.as_deref() == Some(digest.as_str()) {
        Ok(digest)
    } else {
        Err(Error::Changed)
    }
}

pub fn projection_spool(
    scratch: &Path,
    backup: Uuid,
    project: &str,
) -> Result<impl Iterator<Item = Result<PortablePart, Error>> + use<>, Error> {
    fn io(error: std::io::Error) -> Error {
        if error.kind() == std::io::ErrorKind::NotFound {
            Error::Missing
        } else {
            Error::Unproved
        }
    }
    if !scratch.is_absolute() {
        return Err(Error::Unproved);
    }
    let root = scratch.join("projections");
    let generation = root.join(backup.to_string());
    for path in [scratch, root.as_path(), generation.as_path()] {
        let data = symlink_metadata(path).map_err(io)?;
        if !data.is_dir() || data.mode() & 0o077 != 0 {
            return Err(Error::Unproved);
        }
    }
    let key = crate::versions::hash_text(
        ring::digest::digest(&ring::digest::SHA256, project.as_bytes()).as_ref(),
    );
    let file: File = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(generation.join(key))
        .map_err(io)?;
    let metadata = file.metadata().map_err(io)?;
    if !metadata.is_file() || metadata.mode() & 0o077 != 0 {
        return Err(Error::Unproved);
    }
    let mut reader = BufReader::new(file);
    Ok(std::iter::from_fn(move || {
        let mut line = Vec::new();
        match (&mut reader)
            .take((MAX_PART_BYTES + 2) as u64)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => None,
            Ok(_) if line.len() <= MAX_PART_BYTES + 1 && line.last() == Some(&b'\n') => {
                Some(serde_json::from_slice(&line).map_err(|_| Error::Unproved))
            }
            Ok(_) | Err(_) => Some(Err(Error::Unproved)),
        }
    }))
}

pub async fn projection_available(
    db: &mut PgConnection,
    project: &str,
    request: &ExportRequest,
) -> Result<Option<String>, Error> {
    if !request.supported() {
        return Ok(None);
    }
    let generation = request.backup_id.to_string();
    Ok(sqlx::query_scalar(
        "SELECT r.details->>'projection_sha256'
         FROM checklist.internal_receipts r JOIN checklist.backup_generations g ON g.id=r.subject_id
         JOIN checklist.objects m ON m.id=g.manifest_object
         WHERE r.id=$1 AND r.family='portable_projection' AND r.state='verified'
           AND r.project_id=$2 AND r.subject_id=$3 AND r.details->>'format_version'='1'
           AND g.state='complete' AND g.verified_at IS NOT NULL AND m.state='available'
           AND m.bucket_role='operator_recovery' AND m.sha256=g.manifest_sha256
           AND encode(g.manifest_sha256,'hex')=r.details->>'source_sha256'",
    )
    .bind(projection_id(&generation, project))
    .bind(project)
    .bind(&generation)
    .fetch_optional(db)
    .await?)
}

fn projection_id(backup: &str, project: &str) -> String {
    use ring::digest::{SHA256, digest};
    let id = digest(&SHA256, format!("{backup}/{project}").as_bytes());
    format!("portable:{}", crate::versions::hash_text(id.as_ref()))
}

pub(super) struct ProjectionDigest {
    hash: ring::digest::Context,
    parts: usize,
    last_ticket: Option<String>,
}

impl ProjectionDigest {
    pub(super) fn new() -> Self {
        Self {
            hash: ring::digest::Context::new(&ring::digest::SHA256),
            parts: 0,
            last_ticket: None,
        }
    }
    pub(super) fn add(&mut self, project: &str, part: &PortablePart) -> Result<Vec<u8>, Error> {
        match part {
            PortablePart::Project(row) if self.parts == 0 && row.id == project => {}
            PortablePart::Tickets(rows)
                if self.parts > 0 && (1..=MAX_ROWS).contains(&rows.len()) =>
            {
                self.add_tickets(project, rows)?;
            }
            _ => return Err(Error::Unproved),
        }
        let bytes = serde_json::to_vec(part).map_err(|_| Error::Unproved)?;
        if self.parts >= MAX_PARTS || bytes.len() > MAX_PART_BYTES {
            return Err(Error::ScheduleLimit);
        }
        self.hash.update(&(bytes.len() as u64).to_be_bytes());
        self.hash.update(&bytes);
        self.parts += 1;
        Ok(bytes)
    }
    fn add_tickets(&mut self, project: &str, rows: &[PortableTicket]) -> Result<(), Error> {
        for row in rows {
            self.add_ticket(project, row)?;
        }
        Ok(())
    }
    fn add_ticket(&mut self, project: &str, row: &PortableTicket) -> Result<(), Error> {
        if row.project_id != project || self.last_ticket.as_ref().is_some_and(|id| id >= &row.id) {
            return Err(Error::Unproved);
        }
        self.last_ticket = Some(row.id.clone());
        Ok(())
    }
    pub(super) fn finish(self) -> Result<[u8; 32], Error> {
        if self.parts == 0 {
            return Err(Error::Unproved);
        }
        Ok(self.hash.finish().as_ref().try_into().expect("SHA-256"))
    }
}
