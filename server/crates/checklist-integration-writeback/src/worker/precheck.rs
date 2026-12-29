//! Pre-execution eligibility checks for leased write-back actions (`CL-997`, §6.1).

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, ExternalActionKind, ExternalActionReceipt,
    IntegrationProviderRegistry, IntegrationReasonCode,
};
use checklist_store_integrations::{
    ConnectionRecord, ConnectionState, CredentialStorage, ExternalItemDisposition,
    ExternalItemRecord, IntegrationActionRecord, IntegrationLinkRecord, LinkState,
};
use time::OffsetDateTime;

pub(super) struct LoadedContext {
    pub(super) link: IntegrationLinkRecord,
    pub(super) connection: ConnectionRecord,
    pub(super) credential: Option<CredentialStorage>,
    pub(super) item: Option<ExternalItemRecord>,
}

pub(super) enum PrecheckDecision {
    Execute,
    SkipSilent,
    RecordReceipt(ExternalActionReceipt),
}

pub(super) fn precheck_action(
    registry: &IntegrationProviderRegistry,
    action: &IntegrationActionRecord,
    ctx: &LoadedContext,
) -> PrecheckDecision {
    if ctx.link.removed_at.is_some()
        || matches!(
            ctx.link.state,
            LinkState::PausedRestore | LinkState::NoAccount
        )
        || ctx.connection.state == ConnectionState::Revoked
    {
        return PrecheckDecision::SkipSilent;
    }
    let now = OffsetDateTime::now_utc();
    if let Some(receipt) = precheck_item_state(action, ctx.item.as_ref(), now) {
        return PrecheckDecision::RecordReceipt(receipt);
    }
    if registry.require_enabled(&ctx.link.provider_id).is_err() {
        return PrecheckDecision::RecordReceipt(skipped_receipt(
            now,
            ActionAppliedVia::AlreadyInState,
            "Skipped: integration provider is disabled.",
        ));
    }
    if ctx.connection.state != ConnectionState::Active || ctx.credential.is_none() {
        return PrecheckDecision::RecordReceipt(ExternalActionReceipt {
            state: ActionReceiptState::Failed,
            applied_via: None,
            text: "Connection credential is unavailable or revoked.".to_owned(),
            at: now,
            external_action_id: None,
            reason_code: Some(IntegrationReasonCode::CredentialRejected),
        });
    }
    PrecheckDecision::Execute
}

fn precheck_item_state(
    action: &IntegrationActionRecord,
    item: Option<&ExternalItemRecord>,
    now: OffsetDateTime,
) -> Option<ExternalActionReceipt> {
    let Some(item) = item else {
        return Some(skipped_receipt(
            now,
            ActionAppliedVia::ItemGone,
            "Skipped: linked external item is no longer attached to this ticket.",
        ));
    };
    if !matches!(
        item.disposition,
        ExternalItemDisposition::Imported | ExternalItemDisposition::Linked
    ) {
        return Some(skipped_receipt(
            now,
            ActionAppliedVia::ItemGone,
            "Skipped: external item is unlinked or purged.",
        ));
    }
    if matches!(
        action.action_kind,
        ExternalActionKind::Reopen | ExternalActionKind::Unresolve
    ) && item.checklist_closed_by_action_id.is_none()
    {
        return Some(skipped_receipt(
            now,
            ActionAppliedVia::AlreadyInState,
            "Skipped reopen: Checklist did not close or resolve this external item.",
        ));
    }
    None
}

fn skipped_receipt(at: OffsetDateTime, via: ActionAppliedVia, text: &str) -> ExternalActionReceipt {
    ExternalActionReceipt {
        state: ActionReceiptState::Skipped,
        applied_via: Some(via),
        text: text.to_owned(),
        at,
        external_action_id: None,
        reason_code: None,
    }
}
