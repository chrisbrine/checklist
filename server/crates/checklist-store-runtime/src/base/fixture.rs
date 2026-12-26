//! Access to the assembled store's real fences for disposable fixtures.
use super::Store;
use crate::admission::AdmissionKey;
use checklist_store_admission::promotion::{self, RecoveryFence};
use checklist_store_core::Error;
use uuid::Uuid;
#[cfg(feature = "difftest-fixture")]
use {
    crate::{identity::IdentityService, queues::Lease},
    checklist_store_admission::AdmissionStore,
    checklist_store_core::Primary,
};

#[cfg(feature = "difftest-fixture")]
pub fn primary(store: &Store) -> &Primary {
    &store.primary
}

#[cfg(feature = "difftest-fixture")]
pub fn admission(store: &Store) -> &AdmissionStore {
    &store.admission
}

pub async fn recover_fenced(
    store: &Store,
    proof: &RecoveryFence,
    new_incarnation: Uuid,
    fresh_key: AdmissionKey,
) -> Result<Store, Error> {
    let primary = promotion::recover_fenced(
        &store.primary,
        &store.admission_key,
        proof,
        new_incarnation,
        &fresh_key,
    )
    .await?;
    let recovered = Store::with_primary(primary, fresh_key);
    recovered
        .integrations
        .pause_all_links_after_restore()
        .await
        .map_err(|e| e.into_store_error())?;
    Ok(recovered)
}

/// Execute a fixture's exact leased operation with its originally recorded issuer.
#[cfg(feature = "difftest-fixture")]
pub async fn run_project_operation(identity: &IdentityService, lease: &Lease) -> Result<(), Error> {
    identity.run_bound_operation(&mut lease.clone(), None).await
}
