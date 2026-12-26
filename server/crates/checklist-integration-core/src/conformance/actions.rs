//! Registry, idempotent write-back action, mapping and projection conformance checks (§1.6 #6, #8).

use std::sync::Arc;

use crate::conformance::{ConformanceFailure, ConformanceScenario, ensure, fetch_primary_item};
use crate::error::IntegrationRefusalCode;
use crate::manifest::{ProviderCapability, REGISTRY_VERSION};
use crate::model::{
    ActionAppliedVia, ActionReceiptState, ExternalItem, ExternalItemLastReceipt,
    ExternalItemPlannedActions, ExternalItemRef, ExternalItemRefContext, ExternalItemRelation,
    NormalizedExternalState, ProjectedExternalState, StartMode,
};
use crate::registry::IntegrationProviderRegistry;
use crate::source::{IssueSource, WebhookHeaders};
use crate::text::{
    EXTERNAL_NOTE_MAX_BYTES, MarkerStyle, append_idempotency_marker, contains_raw_credential,
    format_idempotency_marker, parse_idempotency_marker, validate_public_safe_comment,
};

const REG_CHECK: &str = "registry_and_manifest";
const ACT_CHECK: &str = "idempotent_action_and_restore_replay";
const MAP_CHECK: &str = "mapping_and_ref_projection";

pub(super) fn check_registry_and_manifest(
    source: Arc<dyn IssueSource>,
) -> Result<(), ConformanceFailure> {
    let provider_id = source.manifest().id.clone();
    let registry = IntegrationProviderRegistry::builder()
        .register_source(Arc::clone(&source))
        .map_err(|err| {
            ConformanceFailure::new(REG_CHECK, format!("enabled registration failed: {err}"))
        })?
        .build();
    ensure(
        registry.registry_version() == REGISTRY_VERSION,
        REG_CHECK,
        "unexpected registry_version",
    )?;
    ensure(
        registry.manifests().len() == 1 && registry.manifest(&provider_id).is_ok(),
        REG_CHECK,
        "manifest lookup failed",
    )?;
    registry.require_enabled(&provider_id).map_err(|code| {
        ConformanceFailure::new(REG_CHECK, format!("require_enabled failed: {code}"))
    })?;
    registry.operational_source(&provider_id).map_err(|code| {
        ConformanceFailure::new(REG_CHECK, format!("operational lookup failed: {code}"))
    })?;
    registry
        .require_capability(&provider_id, ProviderCapability::Intake)
        .map_err(|code| {
            ConformanceFailure::new(REG_CHECK, format!("intake capability check failed: {code}"))
        })?;
    ensure(
        registry.manifest("unknown_provider").err()
            == Some(IntegrationRefusalCode::IntegrationProviderUnknown),
        REG_CHECK,
        "unknown provider did not refuse cleanly",
    )?;
    check_disabled_registry(source, &provider_id)
}

fn check_disabled_registry(
    source: Arc<dyn IssueSource>,
    provider_id: &str,
) -> Result<(), ConformanceFailure> {
    let disabled = IntegrationProviderRegistry::builder()
        .register_source_with_enabled(source, false)
        .map_err(|err| {
            ConformanceFailure::new(REG_CHECK, format!("disabled registration failed: {err}"))
        })?
        .build();
    let manifest = disabled.manifest(provider_id).map_err(|code| {
        ConformanceFailure::new(REG_CHECK, format!("disabled metadata unreadable: {code}"))
    })?;
    ensure(
        disabled.require_enabled(provider_id).err()
            == Some(IntegrationRefusalCode::IntegrationProviderDisabled)
            && disabled.operational_source(provider_id).err()
                == Some(IntegrationRefusalCode::IntegrationProviderDisabled),
        REG_CHECK,
        "disabled provider did not refuse with INTEGRATION_PROVIDER_DISABLED",
    )?;
    let metadata_only = IntegrationProviderRegistry::builder()
        .register_manifest(manifest.clone())
        .map_err(|err| {
            ConformanceFailure::new(
                REG_CHECK,
                format!("manifest-only registration failed: {err}"),
            )
        })?
        .build();
    ensure(
        metadata_only.manifest(provider_id).is_ok(),
        REG_CHECK,
        "metadata-only lookup failed",
    )
}

pub(super) async fn check_idempotent_action(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    validate_action_preconditions(source, scenario)?;
    run_apply_expect(source, scenario, "first", ActionAppliedVia::Executed).await?;
    run_apply_expect(
        source,
        scenario,
        "replay",
        ActionAppliedVia::AlreadyAppliedMarker,
    )
    .await?;
    verify_single_marker_comment(source, scenario).await
}

async fn run_apply_expect(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
    label: &str,
    expected_via: ActionAppliedVia,
) -> Result<(), ConformanceFailure> {
    let receipt = source
        .apply_action(
            &scenario.ctx,
            &scenario.valid_credential,
            &scenario.primary_scope,
            &scenario.action_item_id,
            &scenario.action,
        )
        .await
        .map_err(|err| {
            ConformanceFailure::new(ACT_CHECK, format!("{label} apply_action failed: {err}"))
        })?;
    ensure(
        receipt.state == ActionReceiptState::Applied && receipt.applied_via == Some(expected_via),
        ACT_CHECK,
        format!("expected {expected_via:?} on {label} receipt, got {receipt:?}"),
    )
}

fn validate_action_preconditions(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    ensure(
        scenario.action.comment_body.len() <= EXTERNAL_NOTE_MAX_BYTES,
        ACT_CHECK,
        "action comment exceeds 4000 bytes",
    )?;
    validate_public_safe_comment(&scenario.action.comment_body).map_err(|err| {
        ConformanceFailure::new(
            ACT_CHECK,
            format!("action comment not public-safe: {err:?}"),
        )
    })?;
    ensure(
        !contains_raw_credential(&scenario.action.comment_body),
        ACT_CHECK,
        "action comment contains raw credential",
    )?;
    let marker = &scenario.action.idempotency_marker;
    let html = format_idempotency_marker(marker, MarkerStyle::HtmlComment);
    let bracketed = append_idempotency_marker("ok", marker, MarkerStyle::Bracketed);
    ensure(
        parse_idempotency_marker(&html).as_deref() == Some(marker.as_str())
            && parse_idempotency_marker(&bracketed).as_deref() == Some(marker.as_str()),
        ACT_CHECK,
        "marker round-trip failed",
    )?;
    let registry = IntegrationProviderRegistry::builder()
        .register_manifest(source.manifest().clone())
        .map_err(|err| ConformanceFailure::new(ACT_CHECK, format!("manifest check failed: {err}")))?
        .build();
    registry
        .require_action_supported(&source.manifest().id, scenario.action.kind)
        .map_err(|code| {
            ConformanceFailure::new(ACT_CHECK, format!("action unsupported: {code}"))
        })?;
    Ok(())
}

async fn verify_single_marker_comment(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    let updated = fetch_primary_item(source, scenario, &scenario.action_item_id, ACT_CHECK).await?;
    let marker = scenario.action.idempotency_marker.as_str();
    let hits = updated
        .comments
        .iter()
        .filter(|c| {
            c.checklist_marker.as_deref() == Some(marker)
                || parse_idempotency_marker(&c.body_markdown).as_deref() == Some(marker)
        })
        .count();
    ensure(
        hits == 1,
        ACT_CHECK,
        format!("expected exactly 1 marker comment after replay, found {hits}"),
    )
}

pub(super) async fn check_mapping_and_projection(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    let item = fetch_primary_item(source, scenario, &scenario.full_item_id, MAP_CHECK).await?;
    let mapped = source.map_item_to_draft(&item, &scenario.mapping_config);
    let expected_tag = format!("source:{}", source.manifest().id);
    ensure(
        mapped.tags.contains(&expected_tag) && !mapped.title.trim().is_empty(),
        MAP_CHECK,
        format!("mapped draft missing {expected_tag} tag or title"),
    )?;
    let _ = (
        mapped.kind.as_str(),
        mapped.priority.as_str(),
        StartMode::AllOpen,
        IntegrationRefusalCode::IntegrationProviderUnknown.http_status(),
    );
    verify_ref_projection(source, scenario, &item)
}

fn verify_ref_projection(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
    item: &ExternalItem,
) -> Result<(), ConformanceFailure> {
    let mut resolved = item.clone();
    resolved.normalized_state = NormalizedExternalState::Resolved;
    resolved.state_label = source
        .manifest()
        .state_label(NormalizedExternalState::Resolved)
        .to_owned();
    let projected = ExternalItemRef::from_item(
        &resolved,
        source.manifest(),
        ExternalItemRefContext {
            relation: ExternalItemRelation::Imported,
            planned: Some(ExternalItemPlannedActions {
                on_done_text: "Closes issue on Done".to_owned(),
                on_cancel_text: "Comments on Cancel".to_owned(),
            }),
            last_receipt: Some(ExternalItemLastReceipt {
                state: ActionReceiptState::Applied,
                text: "Resolved.".to_owned(),
                at: scenario.ctx.observed_at,
                reason_code: None,
            }),
            latest_activity_summary: Some("No new comments".to_owned()),
        },
    );
    ensure(
        projected.normalized_state == ProjectedExternalState::Closed
            && projected.state_label == resolved.state_label
            && projected.provider_name == source.manifest().display_name,
        MAP_CHECK,
        "Resolved item did not project to Closed with provider display name and state_label",
    )?;
    ensure(
        source
            .manifest()
            .host_allowed(&scenario.ctx.host, Some(&scenario.ctx.host)),
        MAP_CHECK,
        "request host failed manifest allowlist",
    )?;
    let mut headers = WebhookHeaders::default();
    headers.insert("X-Test", "1");
    let _ = source.parse_webhook_nudge(&headers, b"{}", b"secret");
    Ok(())
}
