use crate::backend::{self, Locator, ObjectProof};
use aws_sdk_s3::{
    Client,
    primitives::ByteStream,
    types::{CompletedMultipartUpload, CompletedPart},
};
use ring::digest;
use serde::{Deserialize, Serialize};
use std::{net::IpAddr, os::fd::OwnedFd, path::Path};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{Error, root::BackupRoot};

const PART_BYTES: usize = 8 * 1024 * 1024;
const MAX_PARTS: usize = 10_000;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileProof {
    pub bytes: u64,
    pub sha256: [u8; 32],
}

impl From<FileProof> for ObjectProof {
    fn from(value: FileProof) -> Self {
        Self {
            bytes: value.bytes,
            sha256: value.sha256,
        }
    }
}

impl FileProof {
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.len() as u64,
            sha256: finish(digest::digest(&digest::SHA256, bytes)),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct StoredObject {
    pub locator: Locator,
    pub proof: FileProof,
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
    pub fn connect(
        endpoint: &str,
        region: &str,
        key: &str,
        secret: &str,
        ca: Option<&[u8]>,
        bucket: &str,
    ) -> Result<Self, Error> {
        let endpoint = backend::origin(endpoint)?;
        if endpoint.scheme() == "http"
            && !endpoint.host_str().is_some_and(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
            })
        {
            return Err(backend::Error::InvalidConfiguration.into());
        }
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

    pub(super) fn is_backup_root(&self) -> bool {
        matches!(self.backend, StorageBackend::BackupRoot(_))
    }

    pub(super) fn recovery_root(&self) -> Result<&BackupRoot, Error> {
        match &self.backend {
            StorageBackend::BackupRoot(root) => Ok(root),
            StorageBackend::S3(_) => Err(Error::Forbidden),
        }
    }

    pub(super) async fn open_backup_file(
        &self,
        locator: &Locator,
    ) -> Result<impl tokio::io::AsyncRead + Unpin, Error> {
        self.require(locator)?;
        match &self.backend {
            StorageBackend::BackupRoot(root) => root.read(locator).await,
            StorageBackend::S3(_) => Err(Error::Forbidden),
        }
    }

    pub(super) async fn finish_retirement(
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

    async fn open(&self, object: &StoredObject) -> Result<(ByteStream, String), Error> {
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
    pub async fn copy_local(
        &self,
        source: &StoredObject,
        destination: &Locator,
    ) -> Result<(), Error> {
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

    pub(crate) async fn ensure_local_copy(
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

    /// Stream between independent endpoints. This keeps at most one upload
    /// part plus transport buffers in memory and verifies on both endpoints.
    pub async fn copy_to(
        &self,
        source: &StoredObject,
        target: &Self,
        destination: &Locator,
    ) -> Result<(), Error> {
        self.require(&source.locator)?;
        if let StorageBackend::BackupRoot(root) = &self.backend {
            let file = root.read(&source.locator).await?;
            return target.upload(destination, file, source.proof).await;
        }
        let (body, _) = self.open(source).await?;
        target
            .upload(destination, body.into_async_read(), source.proof)
            .await
    }

    pub async fn upload_file(
        &self,
        locator: &Locator,
        path: &Path,
        expected: FileProof,
    ) -> Result<(), Error> {
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|_| Error::Unproved)?;
        self.upload(locator, file, expected).await
    }

    pub async fn upload_bytes(&self, locator: &Locator, bytes: &[u8]) -> Result<FileProof, Error> {
        let proof = FileProof::of(bytes);
        self.upload(locator, bytes, proof).await?;
        Ok(proof)
    }

    async fn upload(
        &self,
        locator: &Locator,
        mut reader: impl tokio::io::AsyncRead + Unpin,
        expected: FileProof,
    ) -> Result<(), Error> {
        self.require(locator)?;
        if let StorageBackend::BackupRoot(root) = &self.backend {
            return root.write(locator, reader, expected).await;
        }
        let client = self.s3()?;
        if !self.absent(locator).await?
            || expected.bytes.div_ceil(PART_BYTES as u64) > MAX_PARTS as u64
        {
            return Err(Error::Changed);
        }
        if expected.bytes <= PART_BYTES as u64 {
            let mut bytes = Vec::with_capacity(expected.bytes as usize);
            reader
                .take(expected.bytes + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| Error::Unproved)?;
            if FileProof::of(&bytes) != expected {
                return Err(Error::Unproved);
            }
            client
                .put_object()
                .bucket(&self.bucket)
                .key(locator.key())
                .body(ByteStream::from(bytes))
                .send()
                .await
                .map_err(|_| backend::Error::Store)?;
        } else {
            let created = client
                .create_multipart_upload()
                .bucket(&self.bucket)
                .key(locator.key())
                .send()
                .await
                .map_err(|_| backend::Error::Store)?;
            let id = created.upload_id().ok_or(Error::Unproved)?;
            if let Err(error) = self.multipart(locator, id, &mut reader, expected).await {
                let _ = client
                    .abort_multipart_upload()
                    .bucket(&self.bucket)
                    .key(locator.key())
                    .upload_id(id)
                    .send()
                    .await;
                return Err(error);
            }
        }
        self.verify(&StoredObject {
            locator: locator.clone(),
            proof: expected,
        })
        .await
    }

    async fn multipart(
        &self,
        locator: &Locator,
        id: &str,
        reader: &mut (impl tokio::io::AsyncRead + Unpin),
        expected: FileProof,
    ) -> Result<(), Error> {
        let client = self.s3()?;
        let mut hash = digest::Context::new(&digest::SHA256);
        let mut remaining = expected.bytes;
        let mut parts = Vec::new();
        while remaining > 0 {
            let capacity = remaining.min(PART_BYTES as u64) as usize;
            let mut part = vec![0; capacity];
            reader
                .read_exact(&mut part)
                .await
                .map_err(|_| Error::Unproved)?;
            hash.update(&part);
            let ordinal = parts.len() as i32 + 1;
            let written = client
                .upload_part()
                .bucket(&self.bucket)
                .key(locator.key())
                .upload_id(id)
                .part_number(ordinal)
                .body(ByteStream::from(part))
                .send()
                .await
                .map_err(|_| backend::Error::Store)?;
            parts.push(
                CompletedPart::builder()
                    .part_number(ordinal)
                    .e_tag(written.e_tag().ok_or(Error::Unproved)?)
                    .build(),
            );
            remaining -= capacity as u64;
        }
        if reader.read(&mut [0]).await.map_err(|_| Error::Unproved)? != 0
            || finish(hash.finish()) != expected.sha256
        {
            return Err(Error::Unproved);
        }
        client
            .complete_multipart_upload()
            .bucket(&self.bucket)
            .key(locator.key())
            .upload_id(id)
            .multipart_upload(
                CompletedMultipartUpload::builder()
                    .set_parts(Some(parts))
                    .build(),
            )
            .send()
            .await
            .map_err(|_| backend::Error::Store)?;
        Ok(())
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

pub(super) async fn copy_verified(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    mut writer: impl tokio::io::AsyncWrite + Unpin,
    expected: FileProof,
) -> Result<(), Error> {
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut remaining = expected.bytes;
    let mut buffer = vec![0; 64 * 1024];
    while remaining > 0 {
        let limit = remaining.min(buffer.len() as u64) as usize;
        let size = reader
            .read(&mut buffer[..limit])
            .await
            .map_err(|_| Error::Unproved)?;
        if size == 0 {
            return Err(Error::Unproved);
        }
        remaining -= size as u64;
        hash.update(&buffer[..size]);
        writer
            .write_all(&buffer[..size])
            .await
            .map_err(|_| Error::Unproved)?;
    }
    if reader.read(&mut [0]).await.map_err(|_| Error::Unproved)? != 0
        || finish(hash.finish()) != expected.sha256
    {
        return Err(Error::Unproved);
    }
    writer.flush().await.map_err(|_| Error::Unproved)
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

fn finish(digest: digest::Digest) -> [u8; 32] {
    digest.as_ref().try_into().expect("SHA-256")
}

pub(crate) async fn read_proof(
    mut file: impl tokio::io::AsyncRead + Unpin,
) -> Result<FileProof, Error> {
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut bytes = 0u64;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).await.map_err(|_| Error::Unproved)?;
        if count == 0 {
            break;
        }
        bytes = bytes.checked_add(count as u64).ok_or(Error::Unproved)?;
        hash.update(&buffer[..count]);
    }
    Ok(FileProof {
        bytes,
        sha256: finish(hash.finish()),
    })
}
