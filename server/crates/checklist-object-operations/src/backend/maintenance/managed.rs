use super::super::keys::push_encoded_key;
use super::{Error, Locator, Maintenance, ObjectProof};
use ring::digest;

impl Maintenance {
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

pub(super) fn staging_path(locator: &Locator) -> String {
    let mut path = String::with_capacity(locator.bucket().len() + locator.key().len() + 1);
    path.push_str(locator.bucket());
    path.push('/');
    push_encoded_key(&mut path, locator.key());
    path
}
