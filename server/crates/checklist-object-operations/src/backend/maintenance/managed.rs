use super::{Error, Locator, Maintenance, ObjectProof};
use ring::digest;

impl Maintenance {
    pub async fn bucket_ready(&self) -> Result<(), Error> {
        let started = std::time::Instant::now();
        let req = self.client.head_bucket().bucket(self.buckets.managed());
        let res = req.send().await;
        super::super::metrics::record_s3_op(
            super::super::metrics::S3Op::Head,
            res.is_ok(),
            started.elapsed(),
        );
        res.map_err(|_| Error::Store)?;
        Ok(())
    }

    pub(crate) async fn present_in_verified_bucket(
        &self,
        locator: &Locator,
        catalog: bool,
    ) -> Result<bool, Error> {
        let object = locator.is_final_managed() || locator.staging_upload().is_some();
        let allowed = (catalog && locator.is_import_blob()) || (!catalog && object);
        if locator.bucket() != self.buckets.managed() || !allowed {
            return Err(Error::InvalidKey);
        }
        Ok(!super::super::object_absent(&self.client, locator).await?)
    }

    pub async fn present(&self, locator: &Locator, catalog: bool) -> Result<bool, Error> {
        if self.present_in_verified_bucket(locator, catalog).await? {
            return Ok(true);
        }
        // HEAD can use the same 404 shape for a missing bucket and a missing key.
        self.bucket_ready().await?;
        Ok(false)
    }

    pub async fn put_managed_final(
        &self,
        locator: &Locator,
        proof: &ObjectProof,
        bytes: &[u8],
    ) -> Result<(), Error> {
        if !locator.is_final_managed() {
            return Err(Error::Unverified);
        }
        self.put_verified_if_absent(locator, proof, bytes).await
    }

    pub fn managed_bucket(&self) -> &str {
        self.buckets.managed()
    }

    pub(super) async fn put_verified_if_absent(
        &self,
        locator: &Locator,
        proof: &ObjectProof,
        bytes: &[u8],
    ) -> Result<(), Error> {
        let valid = locator.bucket() == self.buckets.managed()
            && bytes.len() as u64 == proof.bytes
            && digest::digest(&digest::SHA256, bytes).as_ref() == proof.sha256;
        if !valid {
            return Err(Error::Unverified);
        }
        match self.verify(locator, proof).await {
            Ok(()) => return Ok(()),
            Err(Error::Missing) => (),
            Err(error) => return Err(error),
        }
        self.put_fresh(locator, proof, bytes.to_vec()).await
    }
}
