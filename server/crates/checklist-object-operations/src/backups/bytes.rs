use super::{
    Error,
    root::{BackupRoot, CloneOutcome},
};
use crate::backend::{self, Locator};
use aws_sdk_s3::{Client, primitives::ByteStream};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::Arc;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncWrite};

mod proof;

pub(super) use proof::copy_verified;
pub use proof::{FileProof, StoredObject};

type Res<T> = Result<T, Error>;

fn s3_err<E>(_: E) -> Error { backend::Error::Store.into() }

fn map_get_error<R>(err: aws_sdk_s3::error::SdkError<aws_sdk_s3::operation::get_object::GetObjectError, R>) -> backend::Error {
    if err.as_service_error().is_some_and(|s| s.is_no_such_key()) { backend::Error::Missing } else { backend::Error::Store }
}

fn map_head_error(err: backend::Error) -> Error {
    if err == backend::Error::Unverified { Error::Unproved } else { err.into() }
}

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
    pub const MANAGED_COPY_BATCH: usize = checklist_object_backup_root::MANAGED_COPY_BATCH;

    pub fn connect(
        ep: &str,
        region: &str,
        key: &str,
        secret: &str,
        ca: Option<&[u8]>,
        bucket: &str,
    ) -> Res<Self> {
        let ep = backend::maintenance_origin(ep)?;
        Locator::new(bucket, "_checklist_probe")?;
        let s3 = backend::client(&ep, region, key, secret, ca)?;
        Ok(Self {
            backend: StorageBackend::S3(s3),
            bucket: bucket.into(),
        })
    }

    pub fn backup_root(root: Option<&Path>) -> Res<Self> {
        let root = root.unwrap_or_else(|| Path::new(super::DEFAULT_BACKUP_ROOT));
        Self::backup_root_with_identity(root, Path::new(super::DEFAULT_BACKUP_AGE_IDENTITY_FILE))
    }

    pub fn backup_root_with_identity(root: &Path, identity: &Path) -> Res<Self> {
        Ok(Self::from_root(BackupRoot::open(root, identity)?))
    }

    pub fn backup_root_from_fd(root: OwnedFd, identity: &Path) -> Res<Self> {
        Ok(Self::from_root(BackupRoot::from_fd(root, identity)?))
    }

    fn from_root(root: BackupRoot) -> Self {
        Self {
            backend: StorageBackend::BackupRoot(root),
            bucket: "checklist-recovery".into(),
        }
    }

    fn s3(&self) -> Res<&Client> {
        let StorageBackend::S3(c) = &self.backend else { return Err(Error::Forbidden) };
        Ok(c)
    }

    pub fn is_backup_root(&self) -> bool { matches!(self.backend, StorageBackend::BackupRoot(_)) }

    fn root(&self) -> Res<&BackupRoot> {
        let StorageBackend::BackupRoot(r) = &self.backend else { return Err(Error::Forbidden) };
        Ok(r)
    }

    pub async fn spool_reader(&self, f: File) -> Res<impl AsyncRead + Unpin + use<>> {
        Ok(self.root()?.spool_reader(f).await?)
    }

    pub async fn spool_writer<'a>(
        &self,
        f: &'a mut File,
    ) -> Res<impl AsyncWrite + Unpin + use<'a>> {
        Ok(self.root()?.spool_writer(f).await?)
    }

    pub async fn publish_encrypted_spool(&self, l: &Locator, s: &Path, e: FileProof) -> Res<()> {
        self.require(l)?;
        Ok(self.root()?.publish_spool(l.key(), s, e).await?)
    }

    pub async fn remove_backup_batch(&self, locators: &[Locator]) -> Res<()> {
        locators.iter().try_for_each(|l| self.require(l))?;
        let keys: Vec<&str> = locators.iter().map(Locator::key).collect();
        Ok(self.root()?.remove_batch(&keys).await?)
    }

    pub async fn copy_managed_backup_batch(
        &self,
        target: &Self,
        copies: &[(StoredObject, StoredObject)],
        effect: Arc<dyn Send + Sync>,
    ) -> Res<()> {
        self.s3()?;
        copies.iter().try_for_each(|(s, d)| {
            self.require(&s.locator)?;
            target.require(&d.locator)
        })?;
        let specs: Vec<_> = copies
            .iter()
            .map(|(src, dst)| (src.proof, dst.locator.key(), dst.proof))
            .collect();
        target
            .root()?
            .write_managed(&specs, effect, |idx| async move {
                match self.open(&copies[idx].0).await {
                    Ok((body, _)) => Ok(Some(body.into_async_read())),
                    Err(Error::Storage(backend::Error::Missing)) => Ok(None),
                    Err(other) => Err(other),
                }
            })
            .await
    }

    pub async fn clone_backup_batch(
        &self,
        items: &[(StoredObject, Option<Locator>)],
        effect: Arc<dyn Send + Sync>,
    ) -> Res<Vec<CloneOutcome>> {
        items.iter().try_for_each(|(d, p)| {
            self.require(&d.locator)?;
            p.as_ref().map_or(Ok(()), |s| self.require(s))
        })?;
        let specs: Vec<_> = items
            .iter()
            .map(|(dst, prior)| {
                (
                    dst.locator.key(),
                    dst.proof,
                    prior.as_ref().map(Locator::key),
                )
            })
            .collect();
        Ok(self.root()?.clone_batch(&specs, effect).await?)
    }

    pub async fn open_backup_file(&self, l: &Locator) -> Res<impl AsyncRead + Unpin + use<>> {
        self.require(l)?;
        Ok(self.root()?.read(l.key()).await?)
    }

    pub async fn finish_retirement(&self, gen_id: uuid::Uuid, m: &Locator) -> Res<()> {
        self.require(m)?;
        Ok(self.root()?.finish_retirement(gen_id, m.key()).await?)
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn locator(&self, key: &str) -> Res<Locator> {
        Ok(Locator::new(&self.bucket, key)?)
    }

    fn require(&self, loc: &Locator) -> Res<()> {
        (loc.bucket() == self.bucket)
            .then_some(())
            .ok_or(Error::Forbidden)
    }

    pub async fn absent(&self, loc: &Locator) -> Res<bool> {
        self.require(loc)?;
        if let StorageBackend::BackupRoot(root) = &self.backend {
            return Ok(root.absent(loc.key()).await?);
        }
        Ok(backend::object_absent(self.s3()?, loc).await?)
    }

    pub(super) async fn open(&self, obj: &StoredObject) -> Res<(ByteStream, String)> {
        self.require(&obj.locator)?;
        let req = self
            .s3()?
            .get_object()
            .bucket(&self.bucket)
            .key(obj.locator.key());
        let resp = backend::metrics::timed_s3(backend::metrics::S3Op::Get, req.send())
            .await
            .map_err(map_get_error)?;
        let len = resp.content_length().and_then(|n| u64::try_from(n).ok());
        if len != Some(obj.proof.bytes) || resp.content_range().is_some() {
            return Err(Error::Unproved);
        }
        let tag = resp.e_tag().ok_or(Error::Unproved)?.to_owned();
        Ok((resp.body, tag))
    }

    pub async fn verify(&self, obj: &StoredObject) -> Res<()> {
        self.require(&obj.locator)?;
        if let StorageBackend::BackupRoot(root) = &self.backend {
            return Ok(root.verify(obj.locator.key(), obj.proof).await?);
        }
        let (body, _) = self.open(obj).await?;
        copy_verified(body.into_async_read(), tokio::io::sink(), obj.proof).await
    }

    pub async fn remove(&self, loc: &Locator) -> Res<()> {
        self.require(loc)?;
        if let StorageBackend::BackupRoot(root) = &self.backend {
            return Ok(root.remove_batch(&[loc.key()]).await?);
        }
        let req = self
            .s3()?
            .delete_object()
            .bucket(&self.bucket)
            .key(loc.key());
        backend::metrics::timed_s3(backend::metrics::S3Op::Delete, req.send())
            .await
            .map(|_| ())
            .map_err(s3_err)
    }

    fn obj(locator: Locator, proof: FileProof) -> StoredObject {
        StoredObject { locator, proof }
    }

    async fn copy_local(&self, src: &StoredObject, dst: &Locator) -> Res<()> {
        self.require(&src.locator)?;
        let tag = backend::head_verified_etag(
            self.s3()?,
            &src.locator,
            src.proof.bytes,
            &src.proof.sha256,
        )
        .await
        .map_err(map_head_error)?;
        backend::copy_object_conditional(self.s3()?, &src.locator, dst, tag).await?;
        self.verify(&Self::obj(dst.clone(), src.proof)).await
    }

    pub async fn ensure_local_copy(&self, src: &StoredObject, dst: Locator) -> Res<()> {
        if self.absent(&dst).await? {
            self.copy_local(src, &dst).await
        } else {
            self.verify(&Self::obj(dst, src.proof)).await
        }
    }

    pub async fn ensure_bytes(&self, loc: &Locator, bytes: &[u8], proof: FileProof) -> Res<()> {
        self.require(loc)?;
        if FileProof::of(bytes) != proof {
            return Err(Error::Unproved);
        }
        if let StorageBackend::BackupRoot(root) = &self.backend {
            return ensure_backup_root_bytes(root, loc.key(), bytes, proof).await;
        }
        let sha = backend::checksum(&proof.sha256);
        let req = self
            .s3()?
            .put_object()
            .bucket(&self.bucket)
            .key(loc.key())
            .if_none_match("*")
            .checksum_sha256(&sha)
            .body(ByteStream::from(bytes.to_vec()));
        if let Ok(r) = backend::metrics::timed_s3(backend::metrics::S3Op::Put, req.send()).await
            && r.e_tag().is_some()
            && r.checksum_sha256() == Some(sha.as_str())
        {
            return Ok(());
        }
        self.verify(&Self::obj(loc.clone(), proof)).await
    }

    pub async fn upload_bytes(&self, loc: &Locator, bytes: &[u8]) -> Res<FileProof> {
        self.require(loc)?;
        let proof = FileProof::of(bytes);
        if let StorageBackend::BackupRoot(root) = &self.backend {
            root.write(loc.key(), bytes, proof).await?;
            return Ok(proof);
        }
        if !self.absent(loc).await? {
            return Err(Error::Changed);
        }
        let req = self
            .s3()?
            .put_object()
            .bucket(&self.bucket)
            .key(loc.key())
            .body(ByteStream::from(bytes.to_vec()));
        backend::metrics::timed_s3(backend::metrics::S3Op::Put, req.send())
            .await
            .map_err(s3_err)?;
        self.verify(&Self::obj(loc.clone(), proof)).await?;
        Ok(proof)
    }

    pub async fn download(&self, obj: &StoredObject, w: impl AsyncWrite + Unpin) -> Res<()> {
        self.require(&obj.locator)?;
        if let StorageBackend::BackupRoot(root) = &self.backend {
            return copy_verified(root.read(obj.locator.key()).await?, w, obj.proof).await;
        }
        let (body, _) = self.open(obj).await?;
        copy_verified(body.into_async_read(), w, obj.proof).await
    }
}

async fn ensure_backup_root_bytes(root: &BackupRoot, key: &str, bytes: &[u8], proof: FileProof) -> Res<()> {
    if root.absent(key).await? { root.write(key, bytes, proof).await?; } else { root.verify(key, proof).await?; }
    Ok(())
}
