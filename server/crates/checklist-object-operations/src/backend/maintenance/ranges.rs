use super::{Error, Locator, Maintenance, ObjectProof};
use crate::backend::ReadRange;
use ring::digest;

impl Maintenance {
    pub(super) async fn verified(
        &self,
        locator: &Locator,
        expected: &ObjectProof,
    ) -> Result<String, Error> {
        self.verify_stream(locator, expected, |_| {}).await
    }

    async fn hash_stream(
        &self,
        locator: &Locator,
        range: Option<(ReadRange, u64)>,
        expected_len: u64,
        accept: impl FnMut(&[u8]),
    ) -> Result<(Option<String>, digest::Digest), Error> {
        let started = std::time::Instant::now();
        let mut req = self
            .client
            .get_object()
            .bucket(locator.bucket())
            .key(locator.key());
        if let Some((slice, _)) = range {
            req = req.range(slice.header());
        }
        let resp = req.send().await;
        super::super::metrics::record_s3_op(
            super::super::metrics::S3Op::Get,
            resp.is_ok(),
            started.elapsed(),
        );
        let result = resp.map_err(|e| match e.as_service_error() {
            Some(e) if e.is_no_such_key() => Error::Missing,
            _ => Error::Store,
        })?;
        let expected_cr = range.map(|(slice, size)| slice.content_range(size));
        if result.content_length().and_then(|n| u64::try_from(n).ok()) != Some(expected_len)
            || result.content_range() != expected_cr.as_deref()
        {
            return Err(Error::Unverified);
        }
        let tag = result.e_tag().map(str::to_owned);
        let digest = digest_body(result.body, expected_len, accept).await?;
        Ok((tag, digest))
    }

    pub(super) async fn verify_stream(
        &self,
        locator: &Locator,
        expected: &ObjectProof,
        accept: impl FnMut(&[u8]),
    ) -> Result<String, Error> {
        let (tag, digest) = self
            .hash_stream(locator, None, expected.bytes, accept)
            .await?;
        if digest.as_ref() != expected.sha256 {
            return Err(Error::Unverified);
        }
        tag.ok_or(Error::Unverified)
    }

    /// Compute the SHA-256 hex digest of an exact byte range of an immutable managed object.
    pub async fn range_sha256(
        &self,
        locator: &Locator,
        range: ReadRange,
        object_size: u64,
    ) -> Result<String, Error> {
        if locator.bucket() != self.buckets.managed() || !locator.is_final_managed() {
            return Err(Error::InvalidKey);
        }
        let len = range
            .end()
            .checked_sub(range.start())
            .and_then(|d| d.checked_add(1))
            .filter(|_| range.end() < object_size)
            .ok_or(Error::InvalidTransfer)?;
        let (_, digest) = self
            .hash_stream(locator, Some((range, object_size)), len, |_| {})
            .await?;
        Ok(digest.as_ref().iter().map(|b| format!("{b:02x}")).collect())
    }

    pub async fn read_prefix(
        &self,
        locator: &Locator,
        size: u64,
        limit: usize,
    ) -> Result<Vec<u8>, Error> {
        if locator.bucket() != self.buckets.managed() || !locator.is_final_managed() {
            return Err(Error::InvalidKey);
        }
        let len = size.min(limit as u64);
        let range = ReadRange::new(0, len.checked_sub(1).ok_or(Error::InvalidTransfer)?)?;
        let mut bytes = Vec::with_capacity(len as usize);
        self.hash_stream(locator, Some((range, size)), len, |chunk| {
            bytes.extend_from_slice(chunk);
        })
        .await?;
        Ok(bytes)
    }

    pub async fn verify(&self, locator: &Locator, expected: &ObjectProof) -> Result<(), Error> {
        self.verified(locator, expected).await.map(|_| ())
    }

    pub async fn verify_with_head(
        &self,
        locator: &Locator,
        expected: &ObjectProof,
        limit: usize,
    ) -> Result<Vec<u8>, Error> {
        let mut head = Vec::with_capacity(limit.min(expected.bytes as usize));
        self.verify_stream(locator, expected, |chunk| {
            head.extend_from_slice(&chunk[..limit.saturating_sub(head.len()).min(chunk.len())]);
        })
        .await?;
        Ok(head)
    }
}

async fn digest_body(
    mut body: aws_sdk_s3::primitives::ByteStream,
    expected_len: u64,
    mut accept: impl FnMut(&[u8]),
) -> Result<digest::Digest, Error> {
    let (mut hash, mut bytes) = (digest::Context::new(&digest::SHA256), 0u64);
    while let Some(chunk) = body.try_next().await.map_err(|_| Error::Store)? {
        bytes = bytes
            .checked_add(chunk.len() as u64)
            .filter(|&bytes| bytes <= expected_len)
            .ok_or(Error::Unverified)?;
        hash.update(&chunk);
        accept(&chunk);
    }
    if bytes != expected_len {
        return Err(Error::Unverified);
    }
    Ok(hash.finish())
}
