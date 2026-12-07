use super::{
    BackupKey, BackupRoot, Error, File, FileProof, StdFile, StoredObject, copy_verified,
    disk::{disk, file_at, last_parent, new_file_at, remove_file, rename_file, sync, sync_parents},
    encrypt,
};
use crate::{backend::Locator, backups::ExactStorage};
use futures_util::future::join_all;
use std::{ffi::CStr, sync::Arc};
use tokio::{io::AsyncRead, runtime::Handle};

#[derive(Clone)]
struct Publication {
    // The caller's fence outlives cancellation while blocking jobs mutate the directory.
    _effect: Arc<dyn Send + Sync>,
    runtime: Handle,
}

impl BackupRoot {
    pub(in crate::backups) async fn write(
        &self,
        locator: &Locator,
        reader: impl AsyncRead + Unpin,
        expected: FileProof,
    ) -> Result<(), Error> {
        let mut pending = self
            .prepare(BackupKey::new(locator)?, reader, expected, None)
            .await?;
        let root = self.directory.clone();
        disk(move || {
            pending.publish()?;
            sync_parents(&root, &pending.parents)
        })
        .await
    }

    pub(in crate::backups) async fn write_managed(
        &self,
        garage: &ExactStorage,
        copies: &[(StoredObject, StoredObject)],
        effect: Arc<dyn Send + Sync>,
    ) -> Result<(), Error> {
        let directory = managed_directory(copies)?;
        let publication = Publication {
            _effect: effect,
            runtime: Handle::current(),
        };
        let results = join_all(
            copies
                .iter()
                .map(|(source, target)| self.stage_managed(garage, source, target, &publication)),
        )
        .await;
        let staged: Vec<_> = results.into_iter().collect::<Result<_, _>>()?;
        let root = self.clone();
        disk(move || {
            let _publication = publication;
            let parents = root.parents(&directory, false)?.ok_or(Error::Unproved)?;
            staged
                .into_iter()
                .flatten()
                .try_for_each(|mut pending| pending.publish())?;
            sync_parents(&root.directory, &parents)
        })
        .await
    }

    async fn stage_managed(
        &self,
        garage: &ExactStorage,
        source: &StoredObject,
        target: &StoredObject,
        publication: &Publication,
    ) -> Result<Option<PendingFile>, Error> {
        if !self.absent(&target.locator).await? {
            let stream = self.read(&target.locator).await?;
            copy_verified(stream, tokio::io::sink(), target.proof).await?;
            return Ok(None);
        }
        let key = BackupKey::new(&target.locator)?;
        let (body, _) = garage.open(source).await.map_err(|error| match error {
            Error::Storage(crate::backend::Error::Missing) => {
                uuid::Uuid::try_parse_ascii(key.name.as_bytes())
                    .map_or(Error::Unproved, Error::CaptureSourceMissing)
            }
            other => other,
        })?;
        self.prepare(
            key,
            body.into_async_read(),
            target.proof,
            Some(publication.clone()),
        )
        .await
        .map(Some)
    }

    async fn prepare(
        &self,
        key: BackupKey,
        reader: impl AsyncRead + Unpin,
        expected: FileProof,
        publication: Option<Publication>,
    ) -> Result<PendingFile, Error> {
        let root = self.clone();
        let (pending, file) = disk(move || PendingFile::create(&root, key, publication)).await?;
        let mut file = File::from_std(file);
        encrypt(&self.identity, reader, &mut file, expected).await?;
        file.sync_all().await.map_err(|_| Error::Unproved)?;
        let (pending, staged) = disk(move || {
            let staged = file_at(last_parent(&pending.parents), &pending.key.pending)?
                .ok_or(Error::Unproved)?;
            Ok((pending, staged))
        })
        .await?;
        copy_verified(self.decrypt(staged).await?, tokio::io::sink(), expected).await?;
        Ok(pending)
    }
}

fn managed_directory(copies: &[(StoredObject, StoredObject)]) -> Result<BackupKey, Error> {
    let (_, first) = copies.first().ok_or(Error::Forbidden)?;
    let directory = BackupKey::new(&first.locator)?;
    if copies.len() > ExactStorage::MANAGED_COPY_BATCH
        || directory.parents[3].as_c_str() != c"managed"
        || !copies
            .windows(2)
            .all(|pair| pair[0].1.locator.key() < pair[1].1.locator.key())
    {
        return Err(Error::Forbidden);
    }
    for (source, target) in copies {
        if source.proof != target.proof
            || BackupKey::new(&target.locator)?.parents != directory.parents
        {
            return Err(Error::Forbidden);
        }
    }
    Ok(directory)
}

struct PendingFile {
    key: BackupKey,
    parents: Vec<StdFile>,
    armed: bool,
    // Blocking file jobs retain the permit even if the capture future times out.
    publication: Option<Publication>,
}

impl PendingFile {
    fn create(
        root: &BackupRoot,
        key: BackupKey,
        publication: Option<Publication>,
    ) -> Result<(Self, StdFile), Error> {
        let parents = root.parents(&key, true)?.ok_or(Error::Unproved)?;
        let parent = last_parent(&parents);
        if file_at(parent, &key.name)?.is_some() {
            return Err(Error::Changed);
        }
        remove_file(parent, &key.pending)?;
        let file = new_file_at(parent, &key.pending)?;
        Ok((
            Self {
                key,
                parents,
                armed: true,
                publication,
            },
            file,
        ))
    }

    fn publish(&mut self) -> Result<(), Error> {
        let parent = last_parent(&self.parents);
        if file_at(parent, &self.key.name)?.is_some() {
            return Err(Error::Changed);
        }
        rename_file(parent, &self.key.pending, &self.key.name)?;
        self.armed = false;
        Ok(())
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        // The file holds ciphertext even if the task or its reader stops.
        // A process stop leaves its exact path for retry or retirement.
        if !self.armed {
            return;
        }
        let Some(publication) = self.publication.take() else {
            discard_pending(last_parent(&self.parents), &self.key.pending);
            return;
        };
        let parent = self.parents.pop().expect("backup locator has four parents");
        let name = std::mem::take(&mut self.key.pending);
        let runtime = publication.runtime.clone();
        drop(runtime.spawn_blocking(move || {
            let _publication = publication;
            discard_pending(&parent, &name);
        }));
    }
}

fn discard_pending(parent: &StdFile, name: &CStr) {
    if remove_file(parent, name).is_ok() {
        let _ = sync(parent);
    }
}
