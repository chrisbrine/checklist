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
    format_idempotency_marker, has_idempotency_marker, parse_idempotency_marker,
    validate_public_safe_comment,
};

const REG_CHECK: &str = "registry_and_manifest";
const ACT_CHECK: &str = "idempotent_action_and_restore_replay";
const MAP_CHECK: &str = "mapping_and_ref_projection";

fn reg_err<E: std::fmt::Display>(ctx: &'static str) -> impl FnOnce(E) -> ConformanceFailure {
    ConformanceFailure::wrap(REG_CHECK, ctx)
}

pub(super) fn check_registry_and_manifest(
    source: Arc<dyn IssueSource>,
) -> Result<(), ConformanceFailure> {
    let id = source.manifest().id.clone();
    let registry = IntegrationProviderRegistry::builder()
        .register_source(Arc::clone(&source))
        .map_err(reg_err("enabled registration failed"))?
        .build();
    ensure(
        registry.registry_version() == REGISTRY_VERSION
            && registry.manifests().len() == 1
            && registry.manifest(&id).is_ok(),
        REG_CHECK,
        "registry version or manifest lookup failed",
    )?;
    registry
        .require_enabled(&id)
        .map_err(reg_err("require_enabled"))?;
    registry
        .operational_source(&id)
        .map_err(reg_err("operational_source"))?;
    registry
        .require_capability(&id, ProviderCapability::Intake)
        .map_err(reg_err("intake capability"))?;
    ensure(
        registry.manifest("unknown_provider").err()
            == Some(IntegrationRefusalCode::IntegrationProviderUnknown),
        REG_CHECK,
        "unknown provider did not refuse cleanly",
    )?;
    check_disabled_and_metadata_registry(source, &id)
}

fn check_disabled_and_metadata_registry(
    source: Arc<dyn IssueSource>,
    id: &str,
) -> Result<(), ConformanceFailure> {
    let disabled = IntegrationProviderRegistry::builder()
        .register_source_with_enabled(source, false)
        .map_err(reg_err("disabled registration"))?
        .build();
    let manifest = disabled
        .manifest(id)
        .map_err(reg_err("disabled metadata"))?;
    let dis = Some(IntegrationRefusalCode::IntegrationProviderDisabled);
    ensure(
        disabled.require_enabled(id).err() == dis && disabled.operational_source(id).err() == dis,
        REG_CHECK,
        "disabled provider did not refuse with INTEGRATION_PROVIDER_DISABLED",
    )?;
    let meta = IntegrationProviderRegistry::builder()
        .register_manifest(manifest.clone())
        .map_err(reg_err("manifest-only registration"))?
        .build();
    ensure(
        meta.manifest(id).is_ok(),
        REG_CHECK,
        "metadata-only lookup failed",
    )
}

pub(super) async fn check_idempotent_action(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    validate_action_preconditions(source, scenario)?;
    for (label, via) in [
        ("first", ActionAppliedVia::Executed),
        ("replay", ActionAppliedVia::AlreadyAppliedMarker),
    ] {
        let receipt = source
            .apply_action(
                &scenario.ctx,
                &scenario.valid_credential,
                &scenario.primary_scope,
                &scenario.action_item_id,
                &scenario.action,
            )
            .await
            .map_err(|e| {
                ConformanceFailure::new(ACT_CHECK, format!("{label} apply_action failed: {e}"))
            })?;
        ensure(
            receipt.state == ActionReceiptState::Applied && receipt.applied_via == Some(via),
            ACT_CHECK,
            format!("expected {via:?} on {label} receipt, got {receipt:?}"),
        )?;
    }
    let updated = fetch_primary_item(source, scenario, &scenario.action_item_id, ACT_CHECK).await?;
    let marker = scenario.action.idempotency_marker.as_str();
    let hits = updated
        .comments
        .iter()
        .filter(|c| {
            c.checklist_marker.as_deref() == Some(marker)
                || has_idempotency_marker(&c.body_markdown, marker)
        })
        .count();
    ensure(
        hits == 1,
        ACT_CHECK,
        format!("expected 1 marker comment, found {hits}"),
    )
}

fn validate_action_preconditions(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    let body = &scenario.action.comment_body;
    ensure(
        body.len() <= EXTERNAL_NOTE_MAX_BYTES && !contains_raw_credential(body),
        ACT_CHECK,
        "action comment exceeds 4000 bytes or contains raw credential",
    )?;
    validate_public_safe_comment(body)
        .map_err(|e| ConformanceFailure::new(ACT_CHECK, format!("not public-safe: {e:?}")))?;
    let marker = &scenario.action.idempotency_marker;
    let html = format_idempotency_marker(marker, MarkerStyle::HtmlComment);
    let bracketed = append_idempotency_marker("ok", marker, MarkerStyle::Bracketed);
    ensure(
        parse_idempotency_marker(&html).as_deref() == Some(marker.as_str())
            && parse_idempotency_marker(&bracketed).as_deref() == Some(marker.as_str())
            && has_idempotency_marker(&html, marker)
            && has_idempotency_marker(&bracketed, marker),
        ACT_CHECK,
        "marker round-trip failed",
    )?;
    IntegrationProviderRegistry::builder()
        .register_manifest(source.manifest().clone())
        .map_err(ConformanceFailure::wrap(ACT_CHECK, "manifest check"))?
        .build()
        .require_action_supported(&source.manifest().id, scenario.action.kind)
        .map_err(ConformanceFailure::wrap(ACT_CHECK, "action unsupported"))?;
    Ok(())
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
    let manifest = source.manifest();
    let mut resolved = item.clone();
    resolved.normalized_state = NormalizedExternalState::Resolved;
    resolved.state_label = manifest
        .state_label(NormalizedExternalState::Resolved)
        .to_owned();
    let projected = ExternalItemRef::from_item(
        &resolved,
        manifest,
        ExternalItemRefContext {
            relation: ExternalItemRelation::Imported,
            planned: Some(ExternalItemPlannedActions {
                on_done_text: "Closes issue on Done".into(),
                on_cancel_text: "Comments on Cancel".into(),
            }),
            last_receipt: Some(ExternalItemLastReceipt {
                state: ActionReceiptState::Applied,
                text: "Resolved.".into(),
                at: scenario.ctx.observed_at,
                reason_code: None,
            }),
            latest_activity_summary: Some("No new comments".into()),
        },
    );
    ensure(
        projected.normalized_state == ProjectedExternalState::Closed
            && projected.state_label == resolved.state_label
            && projected.provider_name == manifest.display_name
            && manifest.host_allowed(&scenario.ctx.host, Some(&scenario.ctx.host)),
        MAP_CHECK,
        "Resolved projection or request host allowlist check failed",
    )?;
    let mut headers = WebhookHeaders::default();
    headers.insert("X-Test", "1");
    let _ = source.parse_webhook_nudge(&headers, b"{}", b"secret");
    Ok(())
}
