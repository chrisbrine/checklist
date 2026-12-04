//! Project transfer composed with the runtime's verified primary and authority.

mod staging;

use crate::{Store, identity::IdentityService};
use std::sync::Arc;

pub use checklist_store_project_access::transfer::{Input, StageReader, action};
pub use checklist_store_project_transfer::history::retire_for_purged_ticket;
pub use staging::ObjectStageReader;
pub(crate) use staging::StagedIcon;

#[derive(Clone)]
pub struct ProjectTransfer(checklist_store_project_access::transfer::ProjectTransfer);

impl ProjectTransfer {
    pub fn new(store: Arc<Store>, identity: Arc<IdentityService>) -> Self {
        Self(
            checklist_store_project_access::transfer::ProjectTransfer::new(
                store.primary.clone(),
                store.admission.clone(),
                identity.access_handle(),
            ),
        )
    }
}

impl std::ops::Deref for ProjectTransfer {
    type Target = checklist_store_project_access::transfer::ProjectTransfer;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
