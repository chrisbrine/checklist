use super::{Selection, prune_preview};
use checklist_object_recovery::backups::CaptureFiles;
use checklist_store_admission::{ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::path::Path;
use uuid::Uuid;

pub fn require_scratch(path: &Path) -> Result<(), Error> {
    let data = std::fs::symlink_metadata(path).map_err(|_| Error::Fenced)?;
    if !path.is_absolute() || !data.is_dir() || data.file_type().is_symlink() {
        return Err(Error::Fenced);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if data.permissions().mode() & 0o077 != 0 {
            return Err(Error::Fenced);
        }
    }
    Ok(())
}

pub fn create_generation_dir(path: &Path) -> Result<(), Error> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => require_scratch(path),
        Err(_) => Err(Error::Fenced),
    }
}

pub async fn retire_generation_scratch(scratch: &Path, id: Uuid) -> Result<(), Error> {
    let directory = scratch.join(id.to_string());
    match std::fs::symlink_metadata(&directory) {
        Ok(_) => {
            require_scratch(&directory)?;
            let files = CaptureFiles {
                database: &directory.join("database.pg"),
                manifest: &directory.join("manifest.json"),
            };
            files
                .retire()
                .await
                .map_err(|_| Error::EffectRequiresReconciliation)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(Error::Fenced),
    }
}

fn is_capture_spool(name: &str) -> bool {
    for base in ["database.pg", "manifest.json"] {
        if name == base {
            return true;
        }
        if let Some(rest) = name.strip_prefix(base)
            && let Some(id) = rest.strip_prefix(".partial-")
            && Uuid::parse_str(id).is_ok()
        {
            return true;
        }
    }
    false
}

fn has_capture_spool(directory: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return false;
    };
    entries
        .flatten()
        .any(|entry| entry.file_name().to_str().is_some_and(is_capture_spool))
}

pub fn pending_generation_scratch_ids(scratch: &Path) -> Vec<Uuid> {
    let Ok(entries) = std::fs::read_dir(scratch) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in entries.flatten() {
        let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|name| Uuid::parse_str(name).ok())
        else {
            continue;
        };
        let path = entry.path();
        if require_scratch(&path).is_ok() && has_capture_spool(&path) {
            ids.push(id);
        }
    }
    ids.sort_unstable();
    ids
}

pub async fn retire_terminal_scratch(scratch: &Path, ids: &[Uuid]) {
    for &id in ids {
        if let Err(error) = retire_generation_scratch(scratch, id).await {
            eprintln!("private terminal capture scratch deferred [{error:?}]");
        }
    }
}

/// Unindexed capture spools are observable but have no retirement authority.
async fn annotate_orphan_staging(
    db: &mut PgConnection,
    candidates: &[Uuid],
    report: &mut Value,
) -> Result<(), Error> {
    const LIMIT: usize = 200;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT id FROM unnest($1::uuid[]) candidates(id)
         WHERE NOT EXISTS (SELECT FROM checklist.backup_generations g WHERE g.id=candidates.id::text)
           AND NOT EXISTS (SELECT FROM checklist.operations o WHERE o.id=candidates.id)
         ORDER BY id LIMIT $2",
    )
    .bind(candidates)
    .bind((LIMIT + 1) as i64)
    .fetch_all(db)
    .await?;
    report["has_more_orphan_staging"] = json!(ids.len() > LIMIT);
    report["orphan_staging_directories"] = json!(
        ids.iter()
            .take(LIMIT)
            .map(|id| { json!({"operation_id":id,"action":"kept","reason":"unrecorded"}) })
            .collect::<Vec<_>>()
    );
    Ok(())
}

pub async fn preview_retirement(
    db: &mut PgConnection,
    selection: Selection,
    candidates: Option<Vec<Uuid>>,
) -> Result<TransactionWork<Terminal>, Error> {
    let mut report = prune_preview(db, selection).await?;
    if let Some(candidates) = candidates {
        annotate_orphan_staging(db, &candidates, &mut report).await?;
    }
    Ok(TransactionWork::new(Terminal::Success(
        ReceiptBody::Inline(report),
    )))
}
