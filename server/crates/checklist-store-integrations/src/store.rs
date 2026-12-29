//! Pooled verified-primary `IntegrationStore` backed by the dedicated 4-connection
//! `integration_pool` (`docs/external-integrations.md` §2.2).
mod runtime_ops;
use crate::connections::{
    self, CreateConnectionInput, EditConnectionInput, ProviderOAuthCiphertext,
    RevokeConnectionOutcome, RotateOAuthCredentialInput, StoredCiphertextMeta,
};
use crate::error::IntegrationStoreError;
use crate::intake::{self, AtomicIntakeInput, IntakeOutcome};
use crate::items::{
    self, LinkExistingTicketInput, RecordSkippedItemInput, UpdateItemObservationInput,
};
use crate::links::{self, CreateLinkInput, EditLinkInput, RemoveLinkOutcome};
use crate::types::{
    ConnectionRecord, ConnectionState, CredentialStorage, ExternalItemIdentity, ExternalItemRecord,
    IntegrationLinkRecord, LinkHealthState,
};
use checklist_integration_core::{IntegrationReasonCode, LinkCursorState};
use checklist_store_core::{Lane, Primary};
use serde_json::Value;
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::sync::Arc;
use time::OffsetDateTime;
macro_rules! tx_op {
    ($self:expr, $lane:expr, $tx:ident => $body:expr) => {{
        let (mut $tx, _) = $self.primary.begin($lane).await?;
        let out = $body.await?;
        $tx.commit().await?;
        Ok(out)
    }};
    (dirty $self:expr, $tx:ident => $body:expr) => {{
        let (mut $tx, _) = $self.primary.begin(Lane::Write).await?;
        let (res, mutated) = crate::pending::scope_integration_work_mutations($body).await;
        let out = res?;
        $tx.commit().await?;
        if mutated {
            crate::pending::mark_integration_work_pending($self.primary.identity());
        }
        Ok(out)
    }};
}
pub(super) use tx_op;
macro_rules! delegate_tx {
    ($(pub async fn $name:ident(&self $(, $arg:ident : $ty:ty)*) -> $ret:ty => $lane:expr, $target:path;)*) => {$(
        pub async fn $name(&self $(, $arg: $ty)*) -> Result<$ret, IntegrationStoreError> { tx_op!(self, $lane, tx => $target(&mut tx $(, $arg)*)) }
    )*};
    (dirty $(pub async fn $name:ident(&self $(, $arg:ident : $ty:ty)*) -> $ret:ty => $target:path;)*) => {$(
        pub async fn $name(&self $(, $arg: $ty)*) -> Result<$ret, IntegrationStoreError> { tx_op!(dirty self, tx => $target(&mut tx $(, $arg)*)) }
    )*};
}
pub(super) use delegate_tx;
/// Verified-primary integration store running exclusively on its dedicated bounded pool.
#[derive(Clone)]
pub struct IntegrationStore {
    primary: Arc<Primary>,
}
impl IntegrationStore {
    pub fn new(primary: Arc<Primary>) -> Self {
        Self { primary }
    }
    /// Derive a dedicated bounded 4-connection `integration_pool` from `primary`.
    pub fn from_primary(primary: &Primary) -> Self {
        let pool = checklist_store_core::postgres::integration_pool_from(primary.pool());
        debug_assert_eq!(
            pool.options().get_max_connections(),
            checklist_store_core::postgres::INTEGRATION_POOL_MAX_CONNECTIONS
        );
        Self::new(Arc::new(Primary::for_verified_primary(
            pool,
            primary.identity(),
        )))
    }
    pub fn block(&self) {
        self.primary.block();
    }
    pub fn pool(&self) -> &PgPool {
        self.primary.pool()
    }
    delegate_tx! { dirty
        pub async fn create_connection(&self, input: &CreateConnectionInput) -> ConnectionRecord => connections::create_connection;
        pub async fn edit_connection(&self, input: &EditConnectionInput) -> ConnectionRecord => connections::edit_connection;
        pub async fn set_connection_health(&self, id: &str, state: ConnectionState, reason_code: Option<IntegrationReasonCode>, missing_permissions: &[String]) -> ConnectionRecord => connections::set_connection_health;
        pub async fn create_link(&self, input: &CreateLinkInput) -> IntegrationLinkRecord => links::create_link;
    }
    delegate_tx! {
        pub async fn get_connection(&self, id: &str) -> ConnectionRecord => Lane::Read, connections::get_connection;
        pub async fn load_connection_credential(&self, id: &str) -> Option<CredentialStorage> => Lane::Read, connections::load_connection_credential;
        pub async fn load_connection_ciphertext_meta(&self, id: &str) -> Option<StoredCiphertextMeta> => Lane::Read, connections::load_connection_ciphertext_meta;
        pub async fn rotate_connection_credential(&self, id: &str, expected_ciphertext: &[u8], new_ciphertext: &[u8], new_key_version: i16, new_expires_at: Option<OffsetDateTime>) -> bool => Lane::Write, connections::rotate_connection_credential;
        pub async fn rotate_oauth_credential(&self, input: &RotateOAuthCredentialInput<'_>) -> bool => Lane::Write, connections::rotate_oauth_credential;
        pub async fn get_oauth_client_id(&self, provider_id: &str) -> Option<String> => Lane::Read, connections::get_oauth_client_id;
        pub async fn upsert_oauth_client_id(&self, provider_id: &str, client_id: &str, updated_by: &str) -> () => Lane::Write, connections::upsert_oauth_client_id;
        pub async fn seed_oauth_client_id_if_absent(&self, provider_id: &str, client_id: &str, updated_by: &str) -> bool => Lane::Write, connections::seed_oauth_client_id_if_absent;
        pub async fn load_provider_oauth_ciphertext(&self, provider_id: &str, preferred_connection_id: Option<&str>) -> Option<ProviderOAuthCiphertext> => Lane::Read, connections::load_provider_oauth_ciphertext;
        pub async fn get_connections_by_ids(&self, ids: &[String]) -> Vec<ConnectionRecord> => Lane::Read, connections::get_connections_by_ids;
        pub async fn list_connections(&self, provider_id: Option<&str>, state: Option<ConnectionState>, limit: i64) -> Vec<ConnectionRecord> => Lane::Read, connections::list_connections;
        pub async fn list_all_connections(&self, provider_id: Option<&str>, state: Option<ConnectionState>) -> Vec<ConnectionRecord> => Lane::Read, connections::list_all_connections;
        pub async fn has_eligible_active_link(&self) -> bool => Lane::Read, connections::has_eligible_active_link;
        pub async fn revoke_connection(&self, id: &str, expected_revision: i64) -> RevokeConnectionOutcome => Lane::Write, connections::revoke_connection;
        pub async fn get_link(&self, id: &str) -> IntegrationLinkRecord => Lane::Read, links::get_link;
        pub async fn list_links_for_project(&self, project_id: &str) -> Vec<IntegrationLinkRecord> => Lane::Read, links::list_links_for_project;
        pub async fn list_links_for_projects(&self, project_ids: &[String], provider_id: Option<&str>) -> Vec<IntegrationLinkRecord> => Lane::Read, links::list_links_for_projects;
        pub async fn list_active_links(&self) -> Vec<IntegrationLinkRecord> => Lane::Read, links::list_active_links;
        pub async fn list_all_non_removed_links(&self) -> Vec<IntegrationLinkRecord> => Lane::Read, links::list_all_non_removed_links;
        pub async fn edit_link(&self, input: &EditLinkInput) -> IntegrationLinkRecord => Lane::Write, links::edit_link;
        pub async fn set_link_webhook_secret(&self, id: &str, ciphertext: Option<&[u8]>) -> IntegrationLinkRecord => Lane::Write, links::set_link_webhook_secret;
        pub async fn load_link_webhook_secret(&self, id: &str) -> Option<Vec<u8>> => Lane::Read, links::load_link_webhook_secret;
        pub async fn set_link_health(&self, id: &str, health_state: LinkHealthState, last_error_code: Option<IntegrationReasonCode>) -> IntegrationLinkRecord => Lane::Write, links::set_link_health;
        pub async fn update_link_cursor(&self, id: &str, cursor_state: &LinkCursorState, last_run_summary: Option<&Value>, lock_start_mode: bool) -> IntegrationLinkRecord => Lane::Write, links::update_link_cursor;
        pub async fn remove_link(&self, id: &str, expected_revision: i64) -> RemoveLinkOutcome => Lane::Write, links::remove_link;
        pub async fn lookup_external_item(&self, identity: &ExternalItemIdentity) -> Option<ExternalItemRecord> => Lane::Read, items::lookup_external_item;
        pub async fn lookup_latest_external_item(&self, provider_id: &str, host: &str, external_scope: &str, external_id: &str) -> Option<ExternalItemRecord> => Lane::Read, items::lookup_latest_external_item;
        pub async fn lookup_latest_external_items(&self, provider_id: &str, host: &str, external_scope: &str, external_ids: &[String]) -> BTreeMap<String, ExternalItemRecord> => Lane::Read, items::lookup_latest_external_items;
        pub async fn list_ticket_external_items(&self, project_id: &str, task_id: &str) -> Vec<ExternalItemRecord> => Lane::Read, items::list_ticket_external_items;
        pub async fn record_skipped_item(&self, input: &RecordSkippedItemInput) -> ExternalItemRecord => Lane::Write, items::record_skipped_item;
        pub async fn link_existing_ticket(&self, input: &LinkExistingTicketInput) -> ExternalItemRecord => Lane::Write, items::link_existing_ticket;
        pub async fn update_item_observation(&self, input: &UpdateItemObservationInput) -> ExternalItemRecord => Lane::Write, items::update_item_observation;
        pub async fn unlink_external_item(&self, project_id: &str, external_item_id: &str) -> ExternalItemRecord => Lane::Write, items::unlink_external_item;
    }
    pub async fn import_item_atomic(
        &self,
        input: &AtomicIntakeInput,
    ) -> Result<IntakeOutcome, IntegrationStoreError> {
        intake::import_item_atomic(&self.primary, input).await
    }
}
