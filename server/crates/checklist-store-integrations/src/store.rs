//! Pooled verified-primary `IntegrationStore` backed by the dedicated 4-connection
//! `integration_pool` (`docs/external-integrations.md` §2.2).

mod runtime_ops;

use std::sync::Arc;

use checklist_integration_core::{IntegrationReasonCode, LinkCursorState};
use checklist_store_core::{Lane, Primary};
use serde_json::Value;
use sqlx::PgPool;

use crate::connections::{
    self, CreateConnectionInput, EditConnectionInput, RevokeConnectionOutcome,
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

macro_rules! tx_op {
    ($self:expr, $lane:expr, $tx:ident => $body:expr) => {{
        let (mut $tx, _) = $self.primary.begin($lane).await?;
        let out = $body.await?;
        $tx.commit().await?;
        Ok(out)
    }};
}
pub(super) use tx_op;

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

    pub async fn create_connection(
        &self,
        input: &CreateConnectionInput,
    ) -> Result<ConnectionRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => connections::create_connection(&mut tx, input))
    }

    pub async fn get_connection(
        &self,
        id: &str,
    ) -> Result<ConnectionRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => connections::get_connection(&mut tx, id))
    }

    pub async fn load_connection_credential(
        &self,
        id: &str,
    ) -> Result<Option<CredentialStorage>, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => connections::load_connection_credential(&mut tx, id))
    }

    pub async fn list_connections(
        &self,
        provider_id: Option<&str>,
        state: Option<ConnectionState>,
        limit: i64,
    ) -> Result<Vec<ConnectionRecord>, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => connections::list_connections(&mut tx, provider_id, state, limit))
    }

    pub async fn edit_connection(
        &self,
        input: &EditConnectionInput,
    ) -> Result<ConnectionRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => connections::edit_connection(&mut tx, input))
    }

    pub async fn set_connection_health(
        &self,
        id: &str,
        state: ConnectionState,
        reason_code: Option<IntegrationReasonCode>,
        missing_permissions: &[String],
    ) -> Result<ConnectionRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => {
            connections::set_connection_health(&mut tx, id, state, reason_code, missing_permissions)
        })
    }

    pub async fn revoke_connection(
        &self,
        id: &str,
        expected_revision: i64,
    ) -> Result<RevokeConnectionOutcome, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => connections::revoke_connection(&mut tx, id, expected_revision))
    }

    pub async fn create_link(
        &self,
        input: &CreateLinkInput,
    ) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => links::create_link(&mut tx, input))
    }

    pub async fn get_link(&self, id: &str) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => links::get_link(&mut tx, id))
    }

    pub async fn list_links_for_project(
        &self,
        project_id: &str,
    ) -> Result<Vec<IntegrationLinkRecord>, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => links::list_links_for_project(&mut tx, project_id))
    }

    pub async fn list_active_links(
        &self,
    ) -> Result<Vec<IntegrationLinkRecord>, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => links::list_active_links(&mut tx))
    }

    pub async fn edit_link(
        &self,
        input: &EditLinkInput,
    ) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => links::edit_link(&mut tx, input))
    }

    pub async fn set_link_health(
        &self,
        id: &str,
        health_state: LinkHealthState,
        last_error_code: Option<IntegrationReasonCode>,
    ) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => links::set_link_health(&mut tx, id, health_state, last_error_code))
    }

    pub async fn update_link_cursor(
        &self,
        id: &str,
        cursor_state: &LinkCursorState,
        last_run_summary: Option<&Value>,
        lock_start_mode: bool,
    ) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => {
            links::update_link_cursor(&mut tx, id, cursor_state, last_run_summary, lock_start_mode)
        })
    }

    pub async fn remove_link(
        &self,
        id: &str,
        expected_revision: i64,
    ) -> Result<RemoveLinkOutcome, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => links::remove_link(&mut tx, id, expected_revision))
    }

    pub async fn lookup_external_item(
        &self,
        identity: &ExternalItemIdentity,
    ) -> Result<Option<ExternalItemRecord>, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => items::lookup_external_item(&mut tx, identity))
    }

    pub async fn list_ticket_external_items(
        &self,
        project_id: &str,
        task_id: &str,
    ) -> Result<Vec<ExternalItemRecord>, IntegrationStoreError> {
        tx_op!(self, Lane::Read, tx => items::list_ticket_external_items(&mut tx, project_id, task_id))
    }

    pub async fn record_skipped_item(
        &self,
        input: &RecordSkippedItemInput,
    ) -> Result<ExternalItemRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => items::record_skipped_item(&mut tx, input))
    }

    pub async fn link_existing_ticket(
        &self,
        input: &LinkExistingTicketInput,
    ) -> Result<ExternalItemRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => items::link_existing_ticket(&mut tx, input))
    }

    pub async fn update_item_observation(
        &self,
        input: &UpdateItemObservationInput,
    ) -> Result<ExternalItemRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => items::update_item_observation(&mut tx, input))
    }

    pub async fn unlink_external_item(
        &self,
        project_id: &str,
        external_item_id: &str,
    ) -> Result<ExternalItemRecord, IntegrationStoreError> {
        tx_op!(self, Lane::Write, tx => items::unlink_external_item(&mut tx, project_id, external_item_id))
    }

    pub async fn import_item_atomic(
        &self,
        input: &AtomicIntakeInput,
    ) -> Result<IntakeOutcome, IntegrationStoreError> {
        intake::import_item_atomic(&self.primary, input).await
    }
}
