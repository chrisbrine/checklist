//! Compatibility entry points for durable cutover and recovery.
use super::{Error, Store};
use checklist_store_admission::promotion as service;
pub use service::CutoverProof;
impl Store {
    pub async fn promote(&self, proof: CutoverProof) -> Result<(), Error> {
        service::promote(&self.primary, proof).await
    }

    pub async fn fence(&self) -> Result<(), Error> {
        service::fence(&self.primary).await
    }
}
