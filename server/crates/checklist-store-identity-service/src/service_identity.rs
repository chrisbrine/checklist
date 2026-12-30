//! Service-layer `IdentityService` wrapper exposing receipt, compatibility, setup and host routes.

use crate::assembly::{
    AgentAction, BoundReceiptError, BoundReceiptQuery, BoundReceiptRead, ReceiptAddress,
    ReceiptLocator, ServiceRead,
};
use crate::desktop_observations::{
    DeliveryResult, HintAuthority, HintPage, HintScope, HostDeliveryResult, LeaseAction,
    Observation, Target,
};
use crate::native_handoff::Observation as HandoffObservation;
use crate::{
    CompatibilityRequest, broker_setup, compatibility_write, desktop_observations, native_handoff,
    owner_connection,
};
use checklist_domain::identity::MachineHost;
use checklist_store_admission::Receipt;
use checklist_store_core::AuthError;
use checklist_store_identity::Challenge;
use checklist_store_identity_access::broker::SetupChallenge;
use checklist_store_identity_access::{IdentityService as AccessService, Mutation};
use checklist_store_projects::ReadError;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub struct ServiceIdentity(Arc<AccessService>);

impl ServiceIdentity {
    pub fn new(access: Arc<AccessService>) -> Self {
        Self(access)
    }

    pub fn access_handle(&self) -> Arc<AccessService> {
        self.0.clone()
    }

    pub fn compatibility_write<'a>(
        &'a self,
        request: CompatibilityRequest<'a>,
    ) -> BoxFuture<'a, Result<Receipt, ReadError>> {
        compatibility_write::compatibility_write(&self.0, request)
    }

    pub async fn connection_access(
        &self,
        access: &str,
        method: &str,
        project: &str,
        args: &Value,
        signed: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        owner_connection::connection_access(&self.0, access, method, project, args, signed).await
    }

    pub async fn project_setup_challenge(
        &self,
        access: &str,
        request: SetupChallenge,
    ) -> Result<Challenge, AuthError> {
        broker_setup::project_setup_challenge(&self.0, access, request).await
    }

    pub async fn desktop_lease(
        &self,
        bearer: &str,
        target: &Target,
        action: LeaseAction,
    ) -> Result<Value, AuthError> {
        desktop_observations::desktop_lease(&self.0, bearer, target, action).await
    }

    pub async fn desktop_result(
        &self,
        bearer: &str,
        target: &Target,
        id: Uuid,
        result: &DeliveryResult,
    ) -> Result<Value, AuthError> {
        desktop_observations::desktop_result(&self.0, bearer, target, id, result).await
    }

    pub async fn host_delivery_result(
        &self,
        bearer: &str,
        id: &str,
        request: HostDeliveryResult,
    ) -> Result<Value, AuthError> {
        desktop_observations::host_delivery_result(&self.0, bearer, id, request).await
    }

    pub async fn desktop_observation(
        &self,
        bearer: &str,
        target: &Target,
        observation: Observation,
    ) -> Result<Value, AuthError> {
        desktop_observations::desktop_observation(&self.0, bearer, target, observation).await
    }

    pub async fn delivery_hint_page(
        &self,
        bearer: &str,
        cursor: Option<(&HintScope, i64)>,
    ) -> Result<(HintScope, HintPage), AuthError> {
        desktop_observations::delivery_hint_page(&self.0, bearer, cursor).await
    }

    pub async fn open_delivery_hints(
        &self,
        bearer: &str,
        host: Option<&MachineHost>,
    ) -> Result<(HintScope, HintPage), AuthError> {
        desktop_observations::open_delivery_hints(&self.0, bearer, host).await
    }

    pub async fn inactive_delivery_hint(
        &self,
        bearer: &str,
        session: Uuid,
        message: Uuid,
    ) -> Result<(), AuthError> {
        desktop_observations::inactive_delivery_hint(&self.0, bearer, session, message).await
    }

    pub async fn check_delivery_hint_transport(
        &self,
        bearer: &str,
        expected: &HintScope,
        witnesses: &[HintAuthority],
    ) -> Result<(), AuthError> {
        desktop_observations::check_delivery_hint_transport(&self.0, bearer, expected, witnesses)
            .await
    }

    pub async fn native_handoff_worker(
        &self,
        access: &str,
        project: &str,
        method: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        native_handoff::native_handoff_worker(&self.0, access, project, method, args, mutation)
            .await
    }

    pub async fn native_handoff_prepare(
        &self,
        access: &str,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        native_handoff::native_handoff_prepare(&self.0, access, project, args, mutation).await
    }

    pub async fn native_handoff_observe(
        &self,
        access: &str,
        target: &Target,
        observation: HandoffObservation,
    ) -> Result<Value, AuthError> {
        native_handoff::native_handoff_observe(&self.0, access, target, observation).await
    }

    pub async fn receipt_address(
        &self,
        access: &str,
        locator: ReceiptLocator,
    ) -> Result<ReceiptAddress, AuthError> {
        ServiceRead(self.0.read_context())
            .receipt_address(access, locator)
            .await
    }

    pub async fn receipt_response_coverage(
        &self,
        access: &str,
        address: &ReceiptAddress,
        actions: Option<&[AgentAction]>,
    ) -> Result<impl Eq + Send + Sync + use<>, AuthError> {
        ServiceRead(self.0.read_context())
            .receipt_response_coverage(access, address, actions)
            .await
    }

    pub async fn read_bound_receipt(
        &self,
        query: BoundReceiptQuery<'_>,
        actions_for: impl FnOnce(&str) -> Vec<AgentAction>,
        on_authorized: impl FnOnce(),
    ) -> Result<BoundReceiptRead, BoundReceiptError> {
        ServiceRead(self.0.read_context())
            .read_bound_receipt(query, actions_for, on_authorized)
            .await
    }

    pub async fn raw_bound_message(
        &self,
        access: &str,
        project: Option<&str>,
        receipt: &Receipt,
    ) -> Result<Option<Box<serde_json::value::RawValue>>, AuthError> {
        ServiceRead(self.0.read_context())
            .raw_bound_message(access, project, receipt)
            .await
    }

    pub fn compatibility_read<'a>(
        &'a self,
        access: &'a str,
        project: Option<&'a str>,
        method: &'static str,
        args: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ReadError>> {
        Box::pin(async move {
            ServiceRead(self.0.read_context())
                .compatibility_read(access, project, method, args)
                .await
        })
    }
}

impl std::ops::Deref for ServiceIdentity {
    type Target = AccessService;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
