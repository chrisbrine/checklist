use crate::backend::{self, Locator, ObjectProof};
use aws_sdk_s3::{
    Client,
    primitives::ByteStream,
    types::{CompletedMultipartUpload, CompletedPart},
};
use ring::digest;
use serde::{Deserialize, Serialize};
use std::{net::IpAddr, path::Path};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::Error;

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

/// A private, single-bucket client. Construct a separate instance with
/// independent credentials and endpoint for the recovery failure domain.
pub struct ExactStorage {
    client: Client,
    bucket: String,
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
            client: backend::client(&endpoint, region, key, secret, ca)?,
            bucket: bucket.into(),
        })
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
        match self
            .client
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
            .client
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
        self.client
            .delete_object()
            .bucket(&self.bucket)
            .key(locator.key())
            .send()
            .await
            .map_err(|_| backend::Error::Store)?;
        Ok(())
    }

    /// Copy when the caller holds the exact effect's worker fence. An existing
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
        self.client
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
            self.client
                .put_object()
                .bucket(&self.bucket)
                .key(locator.key())
                .body(ByteStream::from(bytes))
                .send()
                .await
                .map_err(|_| backend::Error::Store)?;
        } else {
            let created = self
                .client
                .create_multipart_upload()
                .bucket(&self.bucket)
                .key(locator.key())
                .send()
                .await
                .map_err(|_| backend::Error::Store)?;
            let id = created.upload_id().ok_or(Error::Unproved)?;
            if let Err(error) = self.multipart(locator, id, &mut reader, expected).await {
                let _ = self
                    .client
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
            let written = self
                .client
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
        self.client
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
        mut writer: impl tokio::io::AsyncWrite + Unpin,
    ) -> Result<(), Error> {
        let (mut body, _) = self.open(object).await?;
        let mut hash = digest::Context::new(&digest::SHA256);
        let mut size = 0u64;
        while let Some(bytes) = body.try_next().await.map_err(|_| backend::Error::Store)? {
            size = size
                .checked_add(bytes.len() as u64)
                .ok_or(Error::Unproved)?;
            if size > object.proof.bytes {
                return Err(Error::Unproved);
            }
            hash.update(&bytes);
            writer
                .write_all(&bytes)
                .await
                .map_err(|_| Error::Unproved)?;
        }
        writer.flush().await.map_err(|_| Error::Unproved)?;
        if size == object.proof.bytes && finish(hash.finish()) == object.proof.sha256 {
            Ok(())
        } else {
            Err(Error::Unproved)
        }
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
