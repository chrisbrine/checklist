use std::path::{Path, PathBuf};
use tokio::io::BufReader;
use uuid::Uuid;

use super::Error;

pub(in crate::backups) async fn create_private(path: &Path) -> Result<tokio::fs::File, Error> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    options.open(path).await.map_err(|_| Error::Unproved)
}

pub(super) fn attempt_path(path: &Path, attempt: Uuid) -> Result<PathBuf, Error> {
    let mut name = path.file_name().ok_or(Error::Unproved)?.to_os_string();
    name.push(format!(".partial-{attempt}"));
    Ok(path.with_file_name(name))
}

pub(super) async fn retire_spool(path: &Path) -> Result<(), Error> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(Error::Unproved)?;
    let parent = path.parent().ok_or(Error::Unproved)?;
    let prefix = format!("{name}.partial-");
    let mut entries = tokio::fs::read_dir(parent)
        .await
        .map_err(|_| Error::Unproved)?;
    while let Some(entry) = entries.next_entry().await.map_err(|_| Error::Unproved)? {
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        if file == name
            || file
                .strip_prefix(&prefix)
                .is_some_and(|id| Uuid::parse_str(id).is_ok())
        {
            match tokio::fs::remove_file(entry.path()).await {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(_) => return Err(Error::Unproved),
            }
        }
    }
    sync_parent(path).await
}

pub(super) async fn path_exists(path: &Path) -> Result<bool, Error> {
    tokio::fs::try_exists(path)
        .await
        .map_err(|_| Error::Unproved)
}

pub(super) async fn sync_parent(path: &Path) -> Result<(), Error> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let dir = tokio::fs::File::open(parent)
        .await
        .map_err(|_| Error::Unproved)?;
    dir.sync_all().await.map_err(|_| Error::Unproved)
}

pub(super) async fn complete_file(staged: &Path, complete: &Path) -> Result<(), Error> {
    tokio::fs::rename(staged, complete)
        .await
        .map_err(|_| Error::Unproved)?;
    sync_parent(complete).await
}

pub(super) async fn file_reader(path: &Path) -> Result<BufReader<tokio::fs::File>, Error> {
    Ok(BufReader::new(open_private(path).await?))
}

pub(super) async fn open_private(path: &Path) -> Result<tokio::fs::File, Error> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(path).await.map_err(|_| Error::Unproved)?;
    if !file
        .metadata()
        .await
        .map_err(|_| Error::Unproved)?
        .is_file()
    {
        return Err(Error::Unproved);
    }
    Ok(file)
}
