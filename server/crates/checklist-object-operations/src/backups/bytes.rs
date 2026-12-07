use crate::backend::{self, Locator};
use aws_sdk_s3::{Client, primitives::ByteStream};
use std::{os::fd::OwnedFd, path::Path, sync::Arc};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncWrite},
};

use super::{Error, root::BackupRoot};

mod proof;

pub(super) use proof::copy_verified;
pub use proof::read_proof;
pub use proof::{FileProof, StoredObject};

/// A private, single-namespace store for exact, verified objects.
#[derive(Clone)]
pub struct ExactStorage {
    backend: StorageBackend,
    bucket: String,
}

#[derive(Clone)]
enum StorageBackend {
    S3(Client),
    BackupRoot(BackupRoot),
}

impl ExactStorage {
    pub const MANAGED_COPY_BATCH: usize = 32;

    pub fn connect(
        endpoint: &str,
        region: &str,
        key: &str,
        secret: &str,
        ca: Option<&[u8]>,
        bucket: &str,
    ) -> Result<Self, Error> {
        let endpoint = backend::maintenance_origin(endpoint)?;
        Locator::new(bucket, "_checklist_probe")?;
        Ok(Self {
            backend: StorageBackend::S3(backend::client(&endpoint, region, key, secret, ca)?),
            bucket: bucket.into(),
        })
    }

    pub fn backup_root(root: Option<&Path>) -> Result<Self, Error> {
        let root = root.unwrap_or_else(|| Path::new(super::DEFAULT_BACKUP_ROOT));
        Self::backup_root_with_identity(root, Path::new(super::DEFAULT_BACKUP_AGE_IDENTITY_FILE))
    }

    pub fn backup_root_with_identity(root: &Path, identity: &Path) -> Result<Self, Error> {
        Ok(Self::from_backup_root(BackupRoot::open(root, identity)?))
    }

    pub fn backup_root_from_fd(root: OwnedFd, identity: &Path) -> Result<Self, Error> {
        Ok(Self::from_backup_root(BackupRoot::from_fd(root, identity)?))
    }

    fn from_backup_root(root: BackupRoot) -> Self {
        Self {
            backend: StorageBackend::BackupRoot(root),
            bucket: "checklist-recovery".into(),
        }
    }

    fn s3(&self) -> Result<&Client, Error> {
        match &self.backend {
            StorageBackend::S3(client) => Ok(client),
            StorageBackend::BackupRoot(_) => Err(Error::Forbidden),
        }
    }

    pub fn is_backup_root(&self) -> bool {
        matches!(self.backend, StorageBackend::BackupRoot(_))
    }

    fn recovery_root(&self) -> Result<&BackupRoot, Error> {
        match &self.backend {
            StorageBackend::BackupRoot(root) => Ok(root),
            StorageBackend::S3(_) => Err(Error::Forbidden),
        }
    }

    pub async fn spool_reader(&self, file: File) -> Result<impl AsyncRead + Unpin + use<>, Error> {
        self.recovery_root()?.spool_reader(file).await
    }

    pub async fn spool_writer<'a>(
        &self,
        file: &'a mut File,
    ) -> Result<impl AsyncWrite + Unpin + use<'a>, Error> {
        self.recovery_root()?.spool_writer(file).await
    }

    pub async fn write_backup_file(
        &self,
        locator: &Locator,
        reader: impl AsyncRead + Unpin,
        expected: FileProof,
    ) -> Result<(), Error> {
        self.recovery_root()?.write(locator, reader, expected).await
    }

    /// Copy a bounded group of exact bodies to one encrypted recovery directory.
    /// Returns only after every body and the shared directory are durable.
    /// Retains the caller's effect fence until any blocking filesystem work ends.
    pub async fn copy_managed_backup_batch(
        &self,
        target: &Self,
        copies: &[(StoredObject, StoredObject)],
        effect: Arc<dyn Send + Sync>,
    ) -> Result<(), Error> {
        self.s3()?;
        for (source, destination) in copies {
            self.require(&source.locator)?;
            target.require(&destination.locator)?;
        }
        target
            .recovery_root()?
            .write_managed(self, copies, effect)
            .await
    }

    pub async fn open_backup_file(
        &self,
        locator: &Locator,
    ) -> Result<impl tokio::io::AsyncRead + Unpin, Error> {
        self.require(locator)?;
        match &self.backend {
            StorageBackend::BackupRoot(root) => root.read(locator).await,
            StorageBackend::S3(_) => Err(Error::Forbidden),
        }
    }

    pub async fn finish_retirement(
        &self,
        generation: uuid::Uuid,
        manifest: &Locator,
    ) -> Result<(), Error> {
        self.require(manifest)?;
        match &self.backend {
            StorageBackend::BackupRoot(root) => root.finish_retirement(generation, manifest).await,
            StorageBackend::S3(_) => Err(Error::Forbidden),
        }
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn locator(&self, key: &str) -> Result<Locator, Error> {
        Ok(Locator::new(&self.bucket, key)?)
    }

    fn require(&self, locator: &Locator) -> Result<(), Error> {
        if locator.bucket() == self.bucket {
            Ok(())
        } else {
            Err(Error::Forbidden)
        }
    }

    pub async fn absent(&self, locator: &Locator) -> Result<bool, Error> {
        self.require(locator)?;
        if let StorageBackend::BackupRoot(root) = &self.backend {
            return root.absent(locator).await;
        }
        match self
            .s3()?
            .head_object()
            .bucket(&self.bucket)
            .key(locator.key())
            .send()
            .await
        {
            Ok(_) => Ok(false),
            Err(err) if err.as_service_error().is_some_and(|e| e.is_not_found()) => Ok(true),
            Err(_) => Err(backend::Error::Store.into()),
        }
    }

    pub(super) async fn open(&self, object: &StoredObject) -> Result<(ByteStream, String), Error> {
        self.require(&object.locator)?;
        let response = self
            .s3()?
            .get_object()
            .bucket(&self.bucket)
            .key(object.locator.key())
            .send()
            .await
            .map_err(|err| {
                if err.as_service_error().is_some_and(|e| e.is_no_such_key()) {
                    backend::Error::Missing
                } else {
                    backend::Error::Store
                }
            })?;
        if response
            .content_length()
            .and_then(|n| u64::try_from(n).ok())
            != Some(object.proof.bytes)
            || response.content_range().is_some()
        {
            return Err(Error::Unproved);
        }
        let tag = response.e_tag().ok_or(Error::Unproved)?.to_owned();
        Ok((response.body, tag))
    }

    /// Use one verified GET and verify the exact byte stream independently.
    pub async fn verify(&self, object: &StoredObject) -> Result<(), Error> {
        self.require(&object.locator)?;
        if let StorageBackend::BackupRoot(root) = &self.backend {
            return root.verify(object).await;
        }
        let (body, _) = self.open(object).await?;
        let actual = read_proof(body.into_async_read()).await?;
        if actual == object.proof {
            Ok(())
        } else {
            Err(Error::Unproved)
        }
    }

    pub async fn remove(&self, locator: &Locator) -> Result<(), Error> {
        self.require(locator)?;
        if let StorageBackend::BackupRoot(root) = &self.backend {
            return root.remove(locator).await;
        }
        self.s3()?
            .delete_object()
            .bucket(&self.bucket)
            .key(locator.key())
            .send()
            .await
            .map_err(|_| backend::Error::Store)?;
        Ok(())
    }

    /// Copy within Garage under the exact effect's worker fence. An existing
    /// destination is never replaced.
    async fn copy_local(&self, source: &StoredObject, destination: &Locator) -> Result<(), Error> {
        let (body, tag) = self.open(source).await?;
        if read_proof(body.into_async_read()).await? != source.proof {
            return Err(Error::Unproved);
        }
        if !self.absent(destination).await? {
            return Err(Error::Changed);
        }
        self.s3()?
            .copy_object()
            .bucket(&self.bucket)
            .key(destination.key())
            .copy_source(source.locator.route())
            .copy_source_if_match(tag)
            .send()
            .await
            .map_err(|_| backend::Error::Store)?;
        self.verify(&StoredObject {
            locator: destination.clone(),
            proof: source.proof,
        })
        .await
    }

    pub async fn ensure_local_copy(
        &self,
        source: &StoredObject,
        destination: Locator,
    ) -> Result<(), Error> {
        if self.absent(&destination).await? {
            self.copy_local(source, &destination).await
        } else {
            self.verify(&StoredObject {
                locator: destination,
                proof: source.proof,
            })
            .await
        }
    }

    pub async fn upload_bytes(&self, locator: &Locator, bytes: &[u8]) -> Result<FileProof, Error> {
        self.require(locator)?;
        let proof = FileProof::of(bytes);
        if let StorageBackend::BackupRoot(root) = &self.backend {
            root.write(locator, bytes, proof).await?;
            return Ok(proof);
        }
        if !self.absent(locator).await? {
            return Err(Error::Changed);
        }
        self.s3()?
            .put_object()
            .bucket(&self.bucket)
            .key(locator.key())
            .body(ByteStream::from(bytes.to_vec()))
            .send()
            .await
            .map_err(|_| backend::Error::Store)?;
        self.verify(&StoredObject {
            locator: locator.clone(),
            proof,
        })
        .await?;
        Ok(proof)
    }
    pub async fn download(
        &self,
        object: &StoredObject,
        writer: impl tokio::io::AsyncWrite + Unpin,
    ) -> Result<(), Error> {
        self.require(&object.locator)?;
        if let StorageBackend::BackupRoot(root) = &self.backend {
            return copy_verified(root.read(&object.locator).await?, writer, object.proof).await;
        }
        let (body, _) = self.open(object).await?;
        copy_verified(body.into_async_read(), writer, object.proof).await
    }
}

trait EncodedSource {
    fn route(&self) -> String;
}

impl EncodedSource for Locator {
    fn route(&self) -> String {
        use std::fmt::Write;
        let mut path = format!("{}/", self.bucket());
        for byte in self.key().bytes() {
            if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
                path.push(char::from(byte));
            } else {
                write!(&mut path, "%{byte:02X}").expect("write to string");
            }
        }
        path
    }
}
