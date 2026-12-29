use super::bytes::ExactStorage;
use super::{Error, FileProof, StoredObject};
use crate::backend::{self, Locator};
use checklist_object_backup_root::{BackupRoot as InnerRoot, Error as RootError};
use std::{os::fd::OwnedFd, path::Path, sync::Arc};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncWrite},
};
use uuid::Uuid;

pub use checklist_object_backup_root::{
    CloneOutcome, DEFAULT_BACKUP_AGE_IDENTITY_FILE, DEFAULT_BACKUP_ROOT, evict_page_cache,
};

type Res<T> = Result<T, Error>;

impl From<RootError> for Error {
    fn from(error: RootError) -> Self {
        match error {
            RootError::Forbidden => Self::Forbidden,
            RootError::Missing => Self::Missing,
            RootError::Changed => Self::Changed,
            RootError::Unproved => Self::Unproved,
            RootError::CaptureSourceMissing(id) => Self::CaptureSourceMissing(id),
        }
    }
}

/// Take Fleet's inherited root descriptor before starting the runtime.
///
/// # Safety
/// The caller must own the inherited descriptor and call this at most once,
/// before starting threads or opening any other descriptors.
pub unsafe fn take_recovery_root() -> Res<OwnedFd> {
    Ok(unsafe { checklist_object_backup_root::take_recovery_root() }?)
}

/// Publish Fleet's marker only after the worker has initialized and verified its locks.
pub async fn publish_recovery_ready() -> Res<()> {
    Ok(checklist_object_backup_root::publish_recovery_ready().await?)
}

#[derive(Clone)]
pub(super) struct BackupRoot(InnerRoot);

impl BackupRoot {
    pub(super) fn open(root: &Path, identity: &Path) -> Res<Self> {
        Ok(Self(InnerRoot::open(root, identity)?))
    }

    pub(super) fn from_fd(root: OwnedFd, identity: &Path) -> Res<Self> {
        Ok(Self(InnerRoot::from_fd(root, identity)?))
    }

    pub(super) async fn absent(&self, locator: &Locator) -> Res<bool> {
        Ok(self.0.absent(locator.key()).await?)
    }

    pub(super) async fn read(&self, locator: &Locator) -> Res<impl AsyncRead + Unpin + use<>> {
        Ok(self.0.read(locator.key()).await?)
    }

    pub(super) async fn spool_reader(&self, file: File) -> Res<impl AsyncRead + Unpin + use<>> {
        Ok(self.0.spool_reader(file).await?)
    }

    pub(super) async fn spool_writer<'a>(
        &self,
        file: &'a mut File,
    ) -> Res<impl AsyncWrite + Unpin + use<'a>> {
        Ok(self.0.spool_writer(file).await?)
    }

    pub(super) async fn write(
        &self,
        locator: &Locator,
        reader: impl AsyncRead + Unpin,
        expected: FileProof,
    ) -> Res<()> {
        Ok(self.0.write(locator.key(), reader, expected).await?)
    }

    pub(super) async fn publish_spool(
        &self,
        locator: &Locator,
        spool: &Path,
        expected: FileProof,
    ) -> Res<()> {
        Ok(self.0.publish_spool(locator.key(), spool, expected).await?)
    }

    pub(super) async fn verify(&self, object: &StoredObject) -> Res<()> {
        Ok(self.0.verify(object.locator.key(), object.proof).await?)
    }

    pub(super) async fn remove_batch(&self, locators: &[Locator]) -> Res<()> {
        let keys: Vec<&str> = locators.iter().map(Locator::key).collect();
        Ok(self.0.remove_batch(&keys).await?)
    }

    pub(super) async fn finish_retirement(&self, generation: Uuid, manifest: &Locator) -> Res<()> {
        Ok(self.0.finish_retirement(generation, manifest.key()).await?)
    }

    pub(super) async fn write_managed(
        &self,
        garage: &ExactStorage,
        copies: &[(StoredObject, StoredObject)],
        effect: Arc<dyn Send + Sync>,
    ) -> Res<()> {
        let specs: Vec<(FileProof, &str, FileProof)> = copies
            .iter()
            .map(|(src, dst)| (src.proof, dst.locator.key(), dst.proof))
            .collect();
        self.0
            .write_managed(&specs, effect, |idx| async move {
                match garage.open(&copies[idx].0).await {
                    Ok((body, _)) => Ok(Some(body.into_async_read())),
                    Err(Error::Storage(backend::Error::Missing)) => Ok(None),
                    Err(other) => Err(other),
                }
            })
            .await
    }

    pub(super) async fn clone_batch(
        &self,
        items: &[(StoredObject, Option<Locator>)],
        effect: Arc<dyn Send + Sync>,
    ) -> Res<Vec<CloneOutcome>> {
        let specs: Vec<(&str, FileProof, Option<&str>)> = items
            .iter()
            .map(|(dst, prior)| {
                (
                    dst.locator.key(),
                    dst.proof,
                    prior.as_ref().map(Locator::key),
                )
            })
            .collect();
        Ok(self.0.clone_batch(&specs, effect).await?)
    }
}

#[cfg(test)]
mod tests;
