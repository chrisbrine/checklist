use super::StageReader;
use crate::{
    Error, Store,
    admission::{Caller, Scope},
};
use checklist_domain::project_transfer::Stage;
use object_store::ObjectStore;
use std::sync::Arc;
pub struct ObjectStageReader {
    inner: checklist_store_project_transfer::staging::ObjectStageReader,
}
impl ObjectStageReader {
    pub fn new(
        store: Arc<Store>,
        bucket: Arc<dyn ObjectStore>,
        managed: &str,
        exports: &str,
    ) -> Result<Self, Error> {
        checklist_store_project_transfer::staging::ObjectStageReader::new(
            store.primary.clone(),
            bucket,
            managed,
            exports,
        )
        .map(|inner| Self { inner })
    }

    pub(crate) fn inner(&self) -> &checklist_store_project_transfer::staging::ObjectStageReader {
        &self.inner
    }
}
impl StageReader for ObjectStageReader {
    async fn load(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        upload: &str,
    ) -> Result<Stage, Error> {
        self.inner.load(caller, scope, upload).await
    }
}
