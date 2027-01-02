use super::Commands;
#[cfg(test)]
use axum::http::StatusCode;
use checklist_api::activity::StreamAuthority;
use checklist_api::source_capture;
#[cfg(test)]
use checklist_api_registry_core::wire_receipt;
use checklist_api_registry_core::{
    ActiveReceiptWait, AwaitedReceipt, BoundReceipt, ReceiptWaitDeadline, WaitedReceipt,
    format_message_wire,
};
use checklist_store_admission::Receipt;
#[cfg(test)]
use checklist_store_admission::{OperationState, ReceiptOutcome};
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::identity::{
    AgentAction, BoundReceiptQuery, ReceiptAddress, ReceiptLocator,
};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use wait::wait_for_receipt;

// The journal records the native registration method, not the broker tool name.
// Both the bound read and its response fence must use the action that admitted it.
fn agent_actions(method: &str) -> Vec<AgentAction> {
    if method == source_capture::METHOD {
        return vec![source_capture::ACTION];
    }
    checklist_api_catalog::agent_actions(method)
}

async fn build_receipt_authority(
    commands: &Commands,
    access: &str,
    address: Arc<ReceiptAddress>,
    actions: Option<Arc<[AgentAction]>>,
) -> Result<StreamAuthority, AuthError> {
    let identity = commands.0.config().identity.clone();
    let expected = Arc::new(
        identity
            .receipt_response_coverage(access, &address, actions.as_deref())
            .await?,
    );
    let access = Arc::<str>::from(access);
    let receipt = Arc::new((address, actions));
    Ok(StreamAuthority::new(move || {
        let (identity, expected, access, receipt) = (
            identity.clone(),
            expected.clone(),
            access.clone(),
            receipt.clone(),
        );
        async move {
            identity
                .receipt_response_coverage(&access, &receipt.0, receipt.1.as_deref())
                .await
                .ok()
                .as_ref()
                == Some(expected.as_ref())
        }
    }))
}

impl Commands {
    pub(crate) async fn message_wire(
        &self,
        access: &str,
        project: Option<&str>,
        receipt: &Receipt,
    ) -> Result<Option<String>, AuthError> {
        let Some(body) = self
            .0
            .config()
            .identity
            .raw_bound_message(access, project, receipt)
            .await?
        else {
            return Ok(None);
        };
        format_message_wire(&receipt.command_id, &body).map(Some)
    }

    async fn receipt_response_authority(
        &self,
        access: &str,
        address: Arc<ReceiptAddress>,
        actions: Option<Arc<[AgentAction]>>,
    ) -> Result<StreamAuthority, AuthError> {
        build_receipt_authority(self, access, address, actions).await
    }

    async fn bound_receipt(
        &self,
        access: &str,
        locator: ReceiptLocator,
        project_hint: Option<&str>,
        protection: &ReceiptWaitProtection<'_>,
    ) -> Result<BoundReceipt, AuthError> {
        let owner = checklist_store_core::is_owner_token(access);
        let query = BoundReceiptQuery {
            access,
            locator,
            project_hint,
        };
        let read = match self
            .0
            .config()
            .identity
            .read_bound_receipt(query, agent_actions, || protection.authorize())
            .await
        {
            Ok(read) => read,
            Err(failure) => {
                return self
                    .cover_bound_receipt_error(
                        access,
                        protection,
                        owner,
                        (failure.address, failure.error),
                    )
                    .await;
            }
        };
        let _ = protection.address.set(read.address.clone());
        *protection
            .attachment_recovery
            .lock()
            .expect("attachment recovery") = read.attachment_recovery;
        self.ensure_receipt_cover(access, &read.address, protection, owner)
            .await?;
        let raw = read
            .raw_message
            .map(|body| format_message_wire(&read.receipt.command_id, &body))
            .transpose()?;
        Ok((read.receipt, raw, read.waiting_reason))
    }

    async fn cover_bound_receipt_error(
        &self,
        access: &str,
        protection: &ReceiptWaitProtection<'_>,
        owner: bool,
        (address, error): (Option<ReceiptAddress>, AuthError),
    ) -> Result<BoundReceipt, AuthError> {
        if let Some(address) = address
            && needs_error_coverage(&error, owner)
        {
            let _ = protection.address.set(address.clone());
            self.ensure_receipt_cover(access, &address, protection, owner)
                .await?;
        }
        Err(error)
    }

    async fn ensure_receipt_cover(
        &self,
        access: &str,
        address: &ReceiptAddress,
        protection: &ReceiptWaitProtection<'_>,
        owner: bool,
    ) -> Result<(), AuthError> {
        if protection.proof.get().is_some() {
            return Ok(());
        }
        let actions: Arc<[_]> = if owner {
            Vec::new()
        } else {
            agent_actions(&address.method)
        }
        .into();
        let address = Arc::new(address.clone());
        match self
            .receipt_response_authority(access, address.clone(), Some(actions))
            .await
        {
            Ok(authority) => {
                protection.proof.get_or_init(|| authority);
                Ok(())
            }
            Err(AuthError::Store(Error::Unauthorized)) if owner => {
                let authority = self
                    .receipt_response_authority(access, address.clone(), None)
                    .await?;
                protection.proof.get_or_init(|| authority);
                Err(Error::receipt_unavailable(&address.command_id, Error::Unauthorized).into())
            }
            Err(error) => Err(error),
        }
    }

    #[cfg(test)]
    pub(crate) async fn await_receipt(
        &self,
        access: &str,
        locator: ReceiptLocator,
        project: Option<&str>,
        wait: Option<Duration>,
        transport: Option<&ReceiptWaitDeadline>,
    ) -> (Result<WaitedReceipt, AuthError>, Option<StreamAuthority>) {
        let a = self
            .await_addressed(access, locator, project, wait, transport)
            .await;
        (a.result, a.authority)
    }

    pub(crate) async fn await_addressed(
        &self,
        access: &str,
        locator: ReceiptLocator,
        project: Option<&str>,
        wait: Option<Duration>,
        transport: Option<&ReceiptWaitDeadline>,
    ) -> AwaitedReceipt {
        let protection = ReceiptWaitProtection::new(wait, transport);
        let result = wait_for_receipt(
            || self.bound_receipt(access, locator, project, &protection),
            self.0.wakes().clone(),
            wait,
        )
        .await;
        let proof = protection.proof.into_inner();
        let result = match result {
            Err(AuthError::Store(Error::ReceiptUnavailable { cause, .. })) if proof.is_none() => {
                Err((*cause).into())
            }
            result => result,
        };
        AwaitedReceipt {
            result,
            authority: proof,
            address: protection.address.into_inner(),
            attachment_recovery: protection.attachment_recovery.into_inner().ok().flatten(),
        }
    }
}

struct ReceiptWaitProtection<'a> {
    transport: Option<&'a ReceiptWaitDeadline>,
    active: OnceLock<ActiveReceiptWait<'a>>,
    proof: OnceLock<StreamAuthority>,
    address: OnceLock<ReceiptAddress>,
    attachment_recovery: Mutex<Option<Value>>,
}

impl<'a> ReceiptWaitProtection<'a> {
    fn new(wait: Option<Duration>, transport: Option<&'a ReceiptWaitDeadline>) -> Self {
        Self {
            transport: transport.filter(|_| wait.is_some_and(|duration| !duration.is_zero())),
            active: OnceLock::new(),
            proof: OnceLock::new(),
            address: OnceLock::new(),
            attachment_recovery: Mutex::new(None),
        }
    }

    fn authorize(&self) {
        if let Some(transport) = self.transport {
            self.active.get_or_init(|| transport.begin());
        }
    }
}

fn needs_error_coverage(error: &AuthError, owner: bool) -> bool {
    matches!(
        error,
        AuthError::Store(Error::ReceiptUnavailable { .. } | Error::ResultExpired)
    ) || (owner && matches!(error, AuthError::Store(Error::Unauthorized)))
}

#[cfg(test)]
mod pg_fixture;
#[cfg(test)]
mod pg_tests;
#[cfg(test)]
mod tests;
mod wait;
#[cfg(test)]
mod wait_tests;
