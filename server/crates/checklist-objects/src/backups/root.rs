use super::{
    Error, FileProof, StoredObject,
    bytes::{copy_verified, read_proof},
    capture::create_private,
};
use crate::backend::Locator;
use std::{
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use tokio::{
    fs::{self, DirBuilder, File},
    io::AsyncRead,
};

pub const DEFAULT_BACKUP_ROOT: &str = "/mnt/pool/backups/checklist";

pub(super) struct BackupRoot(PathBuf);

impl BackupRoot {
    pub(super) fn open(root: &Path) -> Result<Self, Error> {
        if !root.is_absolute() {
            return Err(Error::Forbidden);
        }
        let metadata = std::fs::symlink_metadata(root).map_err(|_| Error::Unproved)?;
        if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(Error::Forbidden);
        }
        Ok(Self(root.canonicalize().map_err(|_| Error::Unproved)?))
    }

    /// The worker owns this private tree. Check each component so an
    /// unexpected symlink or non-file cannot redirect backup I/O.
    async fn path(&self, locator: &Locator, create: bool) -> Result<Option<PathBuf>, Error> {
        let mut parts = locator.key().split('/');
        if parts.next() != Some("system")
            || parts.next() != Some("backups")
            || !parts.next().is_some_and(uuid_segment)
            || !matches!(parts.next(), Some("database" | "managed" | "manifest"))
            || !parts.next().is_some_and(uuid_segment)
            || parts.next().is_some()
        {
            return Err(Error::Forbidden);
        }
        let mut path = self.0.clone();
        require_directory(&path).await?;
        let (parents, name) = locator.key().rsplit_once('/').ok_or(Error::Forbidden)?;
        for part in parents.split('/') {
            path.push(part);
            if create {
                match DirBuilder::new().mode(0o700).create(&path).await {
                    Ok(()) => {}
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                    Err(_) => return Err(Error::Unproved),
                }
            }
            match fs::symlink_metadata(&path).await {
                Ok(metadata) if metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0 => {
                }
                Err(error) if error.kind() == ErrorKind::NotFound && !create => return Ok(None),
                _ => return Err(Error::Unproved),
            }
        }
        Ok(Some(path.join(name)))
    }

    pub(super) async fn absent(&self, locator: &Locator) -> Result<bool, Error> {
        match self.path(locator, false).await? {
            Some(path) => missing_file(&path).await,
            None => Ok(true),
        }
    }

    pub(super) async fn read(&self, locator: &Locator) -> Result<File, Error> {
        let path = self.path(locator, false).await?.ok_or(Error::Missing)?;
        if missing_file(&path).await? {
            return Err(Error::Missing);
        }
        File::open(path).await.map_err(|_| Error::Unproved)
    }

    pub(super) async fn verify(&self, object: &StoredObject) -> Result<(), Error> {
        let path = self
            .path(&object.locator, false)
            .await?
            .ok_or(Error::Missing)?;
        if missing_file(&path).await? {
            return Err(Error::Missing);
        }
        let file = File::open(&path).await.map_err(|_| Error::Unproved)?;
        if read_proof(file).await? != object.proof {
            return Err(Error::Unproved);
        }
        self.sync_parents(&path).await
    }

    pub(super) async fn write(
        &self,
        locator: &Locator,
        reader: impl AsyncRead + Unpin,
        expected: FileProof,
    ) -> Result<(), Error> {
        let target = self.path(locator, true).await?.ok_or(Error::Unproved)?;
        if !missing_file(&target).await? {
            return Err(Error::Changed);
        }
        // The effect fence allows a single writer for this exact locator.
        // An interrupted write leaves one private staging file for retry.
        let staged = target.with_extension("pending");
        if !missing_file(&staged).await? {
            fs::remove_file(&staged)
                .await
                .map_err(|_| Error::Unproved)?;
        }
        let mut file = create_private(&staged).await?;
        copy_verified(reader, &mut file, expected).await?;
        file.sync_all().await.map_err(|_| Error::Unproved)?;
        drop(file);
        let stored = File::open(&staged).await.map_err(|_| Error::Unproved)?;
        if read_proof(stored).await? != expected {
            return Err(Error::Unproved);
        }
        fs::rename(&staged, &target)
            .await
            .map_err(|_| Error::Unproved)?;
        self.sync_parents(&target).await
    }

    pub(super) async fn remove(&self, locator: &Locator) -> Result<(), Error> {
        if let Some(path) = self.path(locator, false).await? {
            if !missing_file(&path).await? {
                fs::remove_file(&path).await.map_err(|_| Error::Unproved)?;
            }
            // Replay also syncs the directory if the prior attempt unlinked
            // the file before it could record a durable proof of absence.
            sync_directory(path.parent().ok_or(Error::Unproved)?).await?;
        }
        Ok(())
    }

    pub(super) async fn finish_retirement(
        &self,
        generation: uuid::Uuid,
        manifest: &Locator,
    ) -> Result<(), Error> {
        // Check the same parent chain before removing any empty directories.
        self.path(manifest, false).await?;
        let backups = self.0.join("system/backups");
        let parent = backups.join(generation.to_string());
        if !directory_exists(&parent).await? {
            return sync_directory(&backups).await;
        }
        for kind in ["managed", "database", "manifest"] {
            let directory = parent.join(kind);
            if directory_exists(&directory).await? {
                fs::remove_dir(directory)
                    .await
                    .map_err(|_| Error::Unproved)?;
            }
        }
        fs::remove_dir(parent).await.map_err(|_| Error::Unproved)?;
        sync_directory(&backups).await
    }

    async fn sync_parents(&self, path: &Path) -> Result<(), Error> {
        for directory in path.ancestors().skip(1) {
            sync_directory(directory).await?;
            if directory == self.0 {
                return Ok(());
            }
        }
        Err(Error::Unproved)
    }
}

fn uuid_segment(part: &str) -> bool {
    uuid::Uuid::parse_str(part).is_ok_and(|id| id.to_string() == part)
}

async fn require_directory(path: &Path) -> Result<(), Error> {
    if directory_exists(path).await? {
        Ok(())
    } else {
        Err(Error::Unproved)
    }
}

async fn directory_exists(path: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0 => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        _ => Err(Error::Unproved),
    }
}

async fn missing_file(path: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.is_file() && metadata.permissions().mode() & 0o077 == 0 => {
            Ok(false)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        _ => Err(Error::Unproved),
    }
}

async fn sync_directory(path: &Path) -> Result<(), Error> {
    File::open(path)
        .await
        .map_err(|_| Error::Unproved)?
        .sync_all()
        .await
        .map_err(|_| Error::Unproved)
}
