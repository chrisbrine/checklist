use crate::{Error, Store, queues::Lease};
impl Store {
    pub(crate) async fn park_media_import(
        &self,
        project: &str,
        lease: &Lease,
        imports: &[&str],
    ) -> Result<bool, Error> {
        checklist_store_production_service::production::park_media_import(
            &self.primary,
            project,
            lease,
            imports,
        )
        .await
    }
}
