use super::StageReader;
use crate::{
    Error, Store,
    admission::{Caller, Scope},
};
use checklist_domain::project_transfer::Stage;
pub(crate) use checklist_store_project_transfer::staging::StagedIcon;
use object_store::ObjectStore;
use std::sync::Arc;
use uuid::Uuid;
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

    pub(crate) async fn load_icon(
        &self,
        authority: (Caller<'_>, Scope<'_>),
        upload: Uuid,
    ) -> Result<(StagedIcon, Vec<u8>), Error> {
        self.inner.load_icon(authority, upload).await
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
